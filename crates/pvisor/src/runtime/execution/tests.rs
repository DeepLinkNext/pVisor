use super::*;
use pvisor_core::{
    ExecutionId, ExecutionInfo, ExecutorKind, ExecutorPlan, IsolationKind, SessionId,
};

pub(super) fn execution() -> Execution {
    execution_with(ExecutionState::Created, ExecutorKind::VirtualMachine)
}

fn execution_with(state: ExecutionState, kind: ExecutorKind) -> Execution {
    let status = ExecutionStatus {
        session_id: SessionId::from("execution-test"),
        state,
        execution: ExecutionInfo {
            execution_id: ExecutionId::from("execution-test"),
            number: 1,
            executor: ExecutorPlan {
                name: "test".into(),
                kind,
                isolation: IsolationKind::VirtualMachine,
                capability_plan: Default::default(),
                supports_checkpoint: true,
                supports_migration: false,
            },
            started_at_unix_ms: None,
            finished_at_unix_ms: None,
        },
        updated_at_unix_ms: 1,
        message: None,
    };
    let cancellation = CancellationToken::new();
    Execution::new(
        status,
        crate::executor::vm::control::VmControl::new(cancellation.clone()),
        None,
        cancellation,
    )
}

fn native_controls() -> [OperationKind; 5] {
    use pvisor_core::operation::SnapshotRamStorage;
    [
        OperationKind::Pause {},
        OperationKind::Resume {},
        OperationKind::Offload { file: None },
        OperationKind::Checkpoint {
            request_id: "checkpoint".into(),
            ram_storage: SnapshotRamStorage::Raw,
        },
        OperationKind::Suspend {
            request_id: "suspend".into(),
            ram_storage: SnapshotRamStorage::Raw,
        },
    ]
}

#[tokio::test]
async fn requested_event_failure_or_cancellation_never_dispatches_an_admitted_control() {
    struct RequestGate {
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        reject: bool,
    }

    #[async_trait::async_trait]
    impl TestGate for RequestGate {
        async fn reach(&self, phase: &str) -> anyhow::Result<()> {
            if phase == "vm.control_requested" {
                self.entered.notify_one();
                self.release.notified().await;
                if self.reject {
                    anyhow::bail!("injected requested-event rejection");
                }
            }
            Ok(())
        }
    }

    for reject in [true, false] {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut execution =
                execution_with(ExecutionState::Running, ExecutorKind::VirtualMachine);
            let gate = Arc::new(RequestGate {
                entered: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
                reject,
            });
            execution.gate = Some(gate.clone());
            let caller = execution.clone();
            let pending = tokio::spawn(async move { caller.pause().await });
            gate.entered.notified().await;
            assert_eq!(execution.snapshot().progress.queued, 1);
            assert_eq!(execution.snapshot().progress.in_flight, 0);
            if !reject {
                execution.cancel();
            }
            gate.release.notify_one();
            let error = pending.await.unwrap().unwrap_err();
            assert!(error.to_string().contains(if reject {
                "injected requested-event rejection"
            } else {
                "execution is cancelling"
            }));
            let snapshot = execution.snapshot();
            assert_eq!(snapshot.status.state, ExecutionState::Running);
            assert_eq!(snapshot.progress.queued, 0);
            assert_eq!(snapshot.progress.in_flight, 0);
            assert!(!snapshot.progress.outcome_unknown);
            assert_eq!(execution.cancellation.is_cancelled(), !reject);
            let history = records(&execution).await;
            assert!(matches!(
                history.as_slice(),
                [
                    Input::Initialized { .. },
                    Input::Queued { .. },
                    Input::Failed {
                        effect_unknown: true,
                        ..
                    }
                ]
            ));
            assert!(!replay(&history).unwrap().outcome_unknown);
            if reject {
                // Failure before native dispatch does not poison later admission.
                let id = execution
                    .enqueue(OperationKind::Pause {}, ControlOrigin::Manual)
                    .await
                    .unwrap();
                execution
                    .failed(&id, &anyhow::anyhow!("not dispatched"))
                    .await;
            }
        })
        .await
        .expect("requested-event boundary exceeded five seconds");
    }
}

#[tokio::test]
async fn execution_dispatch_status_and_terminate_work_without_vm_authority() {
    use pvisor_core::host_protocol::{HostExecutionCommand, SessionControlErrorCode};
    let controls = execution_with(ExecutionState::Created, ExecutorKind::Process);
    controls.ready().await;
    let reply = controls
        .dispatch(HostExecutionCommand::Status {})
        .await
        .unwrap();
    assert_eq!(reply.status.session_id, controls.status().session_id);
    assert_eq!(
        reply.status.execution.execution_id,
        controls.status().execution.execution_id
    );
    assert!(reply.value.is_none());
    for kind in native_controls()
        .into_iter()
        .chain([OperationKind::Execute {
            program: "/bin/true".into(),
            args: vec![],
            cwd: None,
        }])
    {
        let error = controls
            .dispatch(HostExecutionCommand::Operation { kind })
            .await
            .unwrap_err();
        assert_eq!(error.code, SessionControlErrorCode::Unsupported);
    }
    assert!(!controls.cancellation.is_cancelled());
    let reply = controls
        .dispatch(HostExecutionCommand::Terminate {})
        .await
        .unwrap();
    assert!(controls.cancellation.is_cancelled());
    assert!(reply.value.is_none());
    // A cancellation acknowledgement must not claim terminal publication.
    assert_eq!(reply.status.state, ExecutionState::Running);
    controls.finish(ExecutionState::Completed, None, 10).await;
    assert_eq!(
        controls
            .dispatch(HostExecutionCommand::Status {})
            .await
            .unwrap()
            .status
            .state,
        ExecutionState::Completed
    );
}

#[tokio::test]
async fn execution_dispatch_routes_all_native_primitives_through_control_checks() {
    use pvisor_core::host_protocol::{HostExecutionCommand, SessionControlErrorCode};
    use pvisor_core::operation::{OperationKind, SnapshotRamStorage};
    let controls = execution_with(ExecutionState::Starting, ExecutorKind::VirtualMachine);
    for kind in native_controls() {
        let error = controls
            .dispatch(HostExecutionCommand::Operation { kind })
            .await
            .unwrap_err();
        assert_eq!(error.code, SessionControlErrorCode::Unavailable);
        assert!(
            error
                .message
                .contains("execution is not running or suspended")
        );
    }
    let error = controls
        .dispatch(HostExecutionCommand::Operation {
            kind: OperationKind::Execute {
                program: "/bin/true".into(),
                args: vec![],
                cwd: None,
            },
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, SessionControlErrorCode::Unsupported);
    let error = controls
        .dispatch(HostExecutionCommand::Operation {
            kind: OperationKind::Checkpoint {
                request_id: String::new(),
                ram_storage: SnapshotRamStorage::Raw,
            },
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, SessionControlErrorCode::InvalidRequest);
    controls.cancel();
    let error = controls
        .dispatch(HostExecutionCommand::Operation {
            kind: OperationKind::Pause {},
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, SessionControlErrorCode::Unavailable);
    assert!(error.message.contains("execution is cancelling"));
}

#[tokio::test(start_paused = true)]
async fn execution_readiness_waits_for_start_and_is_fenced_by_cancellation() {
    let controls = execution_with(ExecutionState::Starting, ExecutorKind::VirtualMachine);
    let pending = controls.clone();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(1), pending.wait_ready())
            .await
            .is_err()
    );
    controls.ready().await;
    pending.wait_ready().await.unwrap();
    let id = controls
        .enqueue(OperationKind::Pause {}, ControlOrigin::Manual)
        .await
        .unwrap();
    controls.mark_dispatched(&id).await.unwrap();
    controls
        .succeeded(
            &id,
            Value::Vm {
                state: VmState::Paused,
                memory: None,
            },
        )
        .await
        .unwrap();
    pending.wait_ready().await.unwrap();
    controls.cancellation.cancel();
    assert!(pending.wait_ready().await.is_err());

    // Cancellation must wake a waiter even before any status update.
    let controls = execution_with(ExecutionState::Starting, ExecutorKind::VirtualMachine);
    let pending = controls.clone();
    let waiter = tokio::spawn(async move { pending.wait_ready().await });
    tokio::task::yield_now().await;
    controls.cancellation.cancel();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(1), waiter)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn execution_readiness_rejects_terminal_and_non_vm_executions() {
    let controls = execution_with(ExecutionState::Starting, ExecutorKind::VirtualMachine);
    controls.finish(ExecutionState::Completed, None, 10).await;
    assert!(controls.wait_ready().await.is_err());
    let controls = execution_with(ExecutionState::Created, ExecutorKind::Process);
    controls.ready().await;
    assert!(controls.wait_ready().await.is_err());
}

async fn records(execution: &Execution) -> Vec<Input> {
    execution.owner.lock().await.inputs.clone()
}

fn replay(inputs: &[Input]) -> anyhow::Result<State> {
    let [Input::Initialized { status }, rest @ ..] = inputs else {
        anyhow::bail!("missing initial state")
    };
    let mut state = State::new(status.clone());
    for input in rest {
        state.apply(input)?;
    }
    Ok(state)
}

#[tokio::test]
async fn execution_history_replays_the_same_pause_resume_state() {
    let execution = execution();
    execution.transition(ExecutionState::Running, None).await;
    for (kind, state) in [
        (OperationKind::Pause {}, VmState::Paused),
        (OperationKind::Resume {}, VmState::Running),
    ] {
        let id = execution
            .enqueue(kind, ControlOrigin::Manual)
            .await
            .unwrap();
        assert_eq!(execution.snapshot().progress.queued, 1);
        execution.mark_dispatched(&id).await.unwrap();
        assert_eq!(execution.snapshot().progress.in_flight, 1);
        execution
            .succeeded(
                &id,
                Value::Vm {
                    state,
                    memory: None,
                },
            )
            .await
            .unwrap();
    }
    let replayed = replay(&records(&execution).await).unwrap();
    assert_eq!(
        serde_json::to_value(&replayed.status).unwrap(),
        serde_json::to_value(execution.status()).unwrap()
    );
    assert!(replayed.pending.is_empty());
    assert!(!replayed.outcome_unknown);
    assert_eq!(execution.snapshot().progress.in_flight, 0);
}

#[rstest::rstest]
#[case::same_owner("execution-test", "execution-test", true)]
#[case::wrong_session("another", "execution-test", false)]
#[case::wrong_execution("execution-test", "another", false)]
#[tokio::test]
async fn checkpoint_commit_requires_both_owner_identities(
    #[case] session: &str,
    #[case] execution_id: &str,
    #[case] accepted: bool,
) {
    use pvisor_core::operation::{ExecutionCheckpoint, SnapshotRamStorage};
    let execution = execution();
    execution.ready().await;
    let id = execution
        .enqueue(
            OperationKind::Checkpoint {
                request_id: "capture".into(),
                ram_storage: SnapshotRamStorage::Raw,
            },
            ControlOrigin::Manual,
        )
        .await
        .unwrap();
    execution.mark_dispatched(&id).await.unwrap();
    let checkpoint = ExecutionCheckpoint {
        snapshot_id: "a".repeat(64),
        store: "/snapshots".into(),
        source_session_id: session.into(),
        source_execution_id: execution_id.into(),
        created_at_unix_ms: 1,
        ram_storage: SnapshotRamStorage::Raw,
    };
    let result = execution
        .succeeded(&id, Value::ExecutionCheckpoint { checkpoint })
        .await;
    assert_eq!(result.is_ok(), accepted);
    assert_eq!(execution.snapshot().progress.outcome_unknown, !accepted);
    if let Err(error) = result {
        assert!(format!("{error:#}").contains("checkpoint belongs to another execution"));
    }
}

#[tokio::test]
async fn execution_rejection_does_not_change_progress_or_launch_work() {
    let execution = execution();
    let before = records(&execution).await.len();
    assert!(
        execution
            .enqueue(OperationKind::Pause {}, ControlOrigin::Manual)
            .await
            .is_err()
    );
    assert_eq!(records(&execution).await.len(), before);
    execution.transition(ExecutionState::Running, None).await;
    let before = records(&execution).await.len();
    assert!(
        execution
            .enqueue(
                OperationKind::Execute {
                    program: "true".into(),
                    args: vec![],
                    cwd: None
                },
                ControlOrigin::Manual
            )
            .await
            .is_err()
    );
    assert_eq!(records(&execution).await.len(), before);
    let before = execution.status();
    assert!(
        execution
            .commit(Input::Lifecycle {
                state: ExecutionState::Running,
                message: Some("x".repeat(MAX_STATUS_MESSAGE)),
                at: 9
            })
            .await
            .is_err()
    );
    assert_eq!(execution.status().state, before.state);
    assert!(execution.snapshot().progress.outcome_unknown);
}

#[tokio::test]
async fn oversized_status_keeps_observations_and_allows_completion() {
    let execution = execution();
    // The local status message exceeds its publication bound.
    execution
        .transition(
            ExecutionState::Running,
            Some("x".repeat(MAX_STATUS_MESSAGE)),
        )
        .await;
    assert_eq!(execution.status().state, ExecutionState::Running);
    assert!(execution.snapshot().progress.outcome_unknown);
    assert!(execution.status().message.is_none());
    assert!(
        execution
            .enqueue(OperationKind::Pause {}, ControlOrigin::Manual)
            .await
            .is_err()
    );
    execution.finish(ExecutionState::Cancelled, None, 10).await;
    assert_eq!(execution.status().state, ExecutionState::Cancelled);
    assert_eq!(execution.status().execution.finished_at_unix_ms, Some(10));
    assert!(execution.snapshot().progress.outcome_unknown);
}

#[tokio::test]
async fn execution_pending_is_bounded_and_cancelled_admission_does_not_poison_controls() {
    let execution = execution();
    execution.transition(ExecutionState::Running, None).await;
    let mut ids = Vec::new();
    for _ in 0..MAX_PENDING {
        ids.push(
            execution
                .enqueue(OperationKind::Pause {}, ControlOrigin::Manual)
                .await
                .unwrap(),
        );
    }
    let before = records(&execution).await.len();
    assert!(
        execution
            .enqueue(OperationKind::Pause {}, ControlOrigin::Manual)
            .await
            .is_err()
    );
    assert_eq!(records(&execution).await.len(), before);
    execution
        .failed(&ids[0], &anyhow::anyhow!("cancelled before dispatch"))
        .await;
    assert!(!execution.snapshot().progress.outcome_unknown);
    execution
        .enqueue(OperationKind::Resume {}, ControlOrigin::Manual)
        .await
        .unwrap();
    execution.mark_dispatched(&ids[1]).await.unwrap();
    execution
        .failed(
            &ids[1],
            &crate::executor::vm::control::ControlFailure::BeforeDispatch(anyhow::anyhow!(
                "unsupported before native transmission"
            ))
            .into(),
        )
        .await;
    assert!(!execution.snapshot().progress.outcome_unknown);
    let rejected = execution
        .enqueue(
            OperationKind::Checkpoint {
                request_id: "rejected".into(),
                ram_storage: pvisor_core::operation::SnapshotRamStorage::Raw,
            },
            ControlOrigin::Manual,
        )
        .await
        .unwrap();
    execution.mark_dispatched(&rejected).await.unwrap();
    execution
        .failed(
            &rejected,
            &crate::executor::vm::control::ControlFailure::Rejected {
                state: VmState::Paused,
                message: "checkpoint requires a running source VM".into(),
            }
            .into(),
        )
        .await;
    assert_eq!(execution.status().state, ExecutionState::Suspended);
    execution
        .transition(ExecutionState::Running, Some("late ready".into()))
        .await;
    assert_eq!(execution.status().state, ExecutionState::Suspended);
    assert!(!execution.snapshot().progress.outcome_unknown);
    assert_eq!(
        replay(&records(&execution).await).unwrap().status.state,
        ExecutionState::Suspended
    );
    execution
        .enqueue(OperationKind::Resume {}, ControlOrigin::Manual)
        .await
        .unwrap();
    execution.mark_dispatched(&ids[2]).await.unwrap();
    execution
        .failed(&ids[2], &anyhow::anyhow!("acknowledgement lost"))
        .await;
    assert!(execution.snapshot().progress.outcome_unknown);
    assert!(
        execution
            .enqueue(OperationKind::Resume {}, ControlOrigin::Manual)
            .await
            .is_err()
    );
    assert!(replay(&records(&execution).await).unwrap().outcome_unknown);
}

#[tokio::test]
async fn execution_termination_remains_available_during_a_native_wait() {
    let execution = execution();
    execution.transition(ExecutionState::Running, None).await;
    let id = execution
        .enqueue(OperationKind::Pause {}, ControlOrigin::Manual)
        .await
        .unwrap();
    execution.mark_dispatched(&id).await.unwrap();
    execution
        .transition(ExecutionState::Cancelling, Some("cancelled".into()))
        .await;
    execution.finish(ExecutionState::Cancelled, None, 50).await;
    execution
        .succeeded(
            &id,
            Value::Vm {
                state: VmState::Paused,
                memory: None,
            },
        )
        .await
        .unwrap();
    execution.transition(ExecutionState::Running, None).await;
    assert_eq!(execution.status().state, ExecutionState::Cancelled);
    assert_eq!(execution.status().execution.finished_at_unix_ms, Some(50));
    assert_eq!(execution.snapshot().progress.in_flight, 0);
    assert_eq!(
        replay(&records(&execution).await).unwrap().status.state,
        ExecutionState::Cancelled
    );
}

#[tokio::test]
async fn confirmed_control_result_is_not_replaced_by_late_failure() {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let execution = execution_with(ExecutionState::Running, ExecutorKind::VirtualMachine);
        let id = execution
            .enqueue(OperationKind::Pause {}, ControlOrigin::Manual)
            .await
            .unwrap();
        execution.mark_dispatched(&id).await.unwrap();
        let dispatched = execution.snapshot();
        assert_eq!(dispatched.progress.in_flight, 1);

        // This is the confirmed-result handoff used after native ACK;
        // the mock result deliberately carries no RAM or VM resources.
        let result = execution
            .succeeded(
                &id,
                Value::Vm {
                    state: VmState::Paused,
                    memory: None,
                },
            )
            .await;
        result.unwrap();
        execution
            .control_error(
                &id,
                &anyhow::anyhow!("late error after ACK"),
                ControlOrigin::Manual,
            )
            .await;
        let observed = execution.snapshot();
        assert_eq!(observed.status.state, ExecutionState::Suspended);
        assert_eq!(observed.progress.queued, 0);
        assert_eq!(observed.progress.in_flight, 0);
        assert!(!observed.progress.outcome_unknown);
        assert!(!execution.cancellation.is_cancelled());
        assert!(observed.status.execution.finished_at_unix_ms.is_none());

        let history = records(&execution).await;
        assert_eq!(history.len(), 4);
        let replayed = replay(&history).unwrap();
        assert_eq!(replayed.status.state, ExecutionState::Suspended);
        assert_eq!(replayed.snapshot().progress.in_flight, 0);
        let next = execution
            .enqueue(OperationKind::Resume {}, ControlOrigin::Manual)
            .await;
        execution
            .failed(&next.unwrap(), &anyhow::anyhow!("not dispatched"))
            .await;
        execution.cancel();
        execution.finish(ExecutionState::Cancelled, None, 50).await;
        let terminal = execution.snapshot();
        assert_eq!(terminal.status.state, ExecutionState::Cancelled);
        assert_eq!(terminal.status.execution.finished_at_unix_ms, Some(50));
        assert!(!terminal.progress.outcome_unknown);
        assert_eq!(
            replay(&records(&execution).await).unwrap().status.state,
            ExecutionState::Cancelled
        );
    })
    .await
    .expect("confirmed-result boundary exceeded five seconds");
}

#[tokio::test]
async fn execution_commit_outlives_its_waiter_and_projects_the_committed_fact() {
    use std::{future::Future, task::Poll};
    for rejected in [false, true] {
        let execution = execution();
        let guard = execution.owner.lock().await;
        let mut pending = Box::pin(execution.commit(Input::Lifecycle {
            state: ExecutionState::Running,
            message: rejected.then(|| "x".repeat(MAX_STATUS_MESSAGE)),
            at: 5,
        }));
        std::future::poll_fn(|cx| {
            assert!(pending.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        drop(pending);
        let mut status = execution.subscribe();
        drop(guard);
        tokio::time::timeout(std::time::Duration::from_secs(5), status.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(execution.status().state, ExecutionState::Running);
        let snapshot = execution.snapshot();
        assert_eq!(snapshot.progress.outcome_unknown, rejected);
        assert_eq!(
            replay(&records(&execution).await).unwrap().status.state,
            if rejected {
                ExecutionState::Created
            } else {
                ExecutionState::Running
            }
        );
    }
}

#[tokio::test]
async fn query_snapshot_stays_coherent_while_a_transition_waits_for_the_owner() {
    use std::{future::Future, task::Poll};
    let execution = execution();
    let before = execution.snapshot();
    let guard = execution.owner.lock().await;
    let mut pending = Box::pin(execution.ready());
    std::future::poll_fn(|cx| {
        assert!(pending.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    assert_eq!(
        serde_json::to_value(execution.snapshot()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    drop(guard);
    pending.await;
    assert_eq!(execution.snapshot().status.state, ExecutionState::Running);
}

#[tokio::test]
async fn new_owner_never_reuses_pending_work() {
    let execution = execution();
    execution.transition(ExecutionState::Running, None).await;
    let id = execution
        .enqueue(OperationKind::Pause {}, ControlOrigin::Manual)
        .await
        .unwrap();
    execution.mark_dispatched(&id).await.unwrap();
    assert_eq!(execution.snapshot().progress.in_flight, 1);
    drop(execution);
    let replacement = execution_with(ExecutionState::Created, ExecutorKind::VirtualMachine);
    replacement.ready().await;
    assert!(replacement.mark_dispatched(&id).await.is_err());
    assert_eq!(replacement.snapshot().progress.queued, 0);
    assert_eq!(replacement.snapshot().progress.in_flight, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshots_match_a_single_history_prefix_during_native_results() {
    let execution = execution();
    execution.ready().await;
    let writer = execution.clone();
    let writes = tokio::spawn(async move {
        for _ in 0..24 {
            for (kind, state) in [
                (OperationKind::Pause {}, VmState::Paused),
                (OperationKind::Resume {}, VmState::Running),
            ] {
                let id = writer.enqueue(kind, ControlOrigin::Manual).await.unwrap();
                writer.mark_dispatched(&id).await.unwrap();
                writer
                    .succeeded(
                        &id,
                        Value::Vm {
                            state,
                            memory: None,
                        },
                    )
                    .await
                    .unwrap();
            }
        }
    });
    for _ in 0..80 {
        let owner = execution.owner.lock().await;
        let snapshot = execution.snapshot();
        let reconstructed = replay(&owner.inputs).unwrap();
        assert_eq!(
            serde_json::to_value(snapshot.status).unwrap(),
            serde_json::to_value(reconstructed.status).unwrap()
        );
        let dispatched = reconstructed
            .pending
            .values()
            .filter(|op| op.dispatched)
            .count();
        assert_eq!(snapshot.progress.in_flight, dispatched);
        assert_eq!(
            snapshot.progress.queued + dispatched,
            reconstructed.pending.len()
        );
    }
    writes.await.unwrap();
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn cooperative_manual_rejection_keeps_the_execution_and_delivery_available() {
    let mut execution = execution();
    execution.ready().await;
    let coordinator = super::super::wait_coordinator::WaitCoordinator::new(
        Arc::new(execution.clone()),
        crate::CooperativeModelWait::default(),
    );
    execution.wait_coordinator = Some(coordinator.clone());
    // No attached channel: the real VM adapter rejects before transmitting bytes.
    let error = execution.pause().await.unwrap_err();
    assert!(
        error
            .downcast_ref::<crate::executor::vm::control::ControlFailure>()
            .is_some()
    );
    assert!(!execution.cancellation().is_cancelled());
    let snapshot = execution.snapshot();
    assert_eq!(snapshot.status.state, ExecutionState::Running);
    assert!(!snapshot.progress.outcome_unknown);
    assert_eq!(snapshot.progress.queued + snapshot.progress.in_flight, 0);
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        coordinator.passive_delivery(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(execution.resume().await.is_err());
    assert!(!execution.cancellation().is_cancelled());
}

#[tokio::test]
async fn only_unknown_controls_or_unreleased_automatic_pauses_cancel_execution() {
    use crate::executor::vm::control::ControlFailure;
    for origin in [ControlOrigin::Manual, ControlOrigin::ModelWait] {
        for (known, state) in [
            (true, VmState::Running),
            (true, VmState::Paused),
            (false, VmState::Running),
        ] {
            let execution = execution();
            execution.ready().await;
            let id = execution
                .enqueue(OperationKind::Pause {}, origin)
                .await
                .unwrap();
            execution.mark_dispatched(&id).await.unwrap();
            let error: anyhow::Error = if known {
                ControlFailure::Rejected {
                    state,
                    message: "known healthy rejection".into(),
                }
                .into()
            } else {
                anyhow::anyhow!("native acknowledgement lost")
            };
            execution.control_error(&id, &error, origin).await;
            assert_eq!(
                execution.cancellation().is_cancelled(),
                !known || (origin == ControlOrigin::ModelWait && state == VmState::Paused)
            );
            assert_eq!(execution.snapshot().progress.outcome_unknown, !known);
        }
    }
}

#[tokio::test]
async fn idle_failures_are_recorded_and_only_execution_chooses_cancellation() {
    let execution = execution();
    execution.ready().await;
    let error = crate::executor::vm::control::ControlFailure::BeforeDispatch(anyhow::anyhow!(
        "idle pause unavailable"
    ))
    .into();
    execution.wait_failed(&error).await;
    assert!(!execution.cancellation().is_cancelled());
    let before = execution.snapshot();
    execution
        .wait_failed(&anyhow::anyhow!("idle retirement acknowledgement lost"))
        .await;
    let after = execution.snapshot();
    assert!(execution.cancellation().is_cancelled());
    assert_eq!(after.status.state, ExecutionState::Cancelling);
    assert_ne!(before.status.state, after.status.state);
    let history = records(&execution).await;
    assert_eq!(
        replay(&history).unwrap().status.state,
        ExecutionState::Cancelling
    );
}
