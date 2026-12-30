use proptest::prelude::*;
use pvisor_core::{
    CapabilityDimension, EnforcementPlan, ExecutionState,
    event::{Event, Fact, Granularity, Level, Origin, VERSION},
    operation::{
        Context, OPERATION_VERSION, Operation, OperationDecision, OperationKind,
        OperationObservation, Outcome, Placement, Value,
    },
};
use std::collections::BTreeMap;

#[test]
fn executor_records_preserve_supported_identities_and_reject_retired_kinds() {
    use pvisor_core::{ExecutorIdentity, ExecutorKind, ExecutorPlan, IsolationKind};
    use serde_json::json;

    for (kind, wire) in [
        (ExecutorKind::Process, "process"),
        (ExecutorKind::Container, "container"),
        (ExecutorKind::VirtualMachine, "virtual_machine"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<ExecutorKind>(json!(wire)).unwrap(),
            kind
        );
    }
    for (isolation, wire) in [
        (IsolationKind::HostProcess, "host_process"),
        (IsolationKind::RootlessProcess, "rootless_process"),
        (IsolationKind::SandboxedProcess, "sandboxed_process"),
        (IsolationKind::Container, "container"),
        (IsolationKind::VirtualMachine, "virtual_machine"),
    ] {
        assert_eq!(serde_json::to_value(isolation).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<IsolationKind>(json!(wire)).unwrap(),
            isolation
        );
    }

    for (kind, isolation) in [
        ("process", "host_process"),
        ("wasm", "host_process"),
        ("remote", "host_process"),
        ("process", "wasm"),
    ] {
        let mut record = json!({"name": "custom", "kind": kind, "isolation": isolation});
        let supported = kind == "process" && isolation == "host_process";
        assert_eq!(
            serde_json::from_value::<ExecutorIdentity>(record.clone()).is_ok(),
            supported
        );
        record["supports_checkpoint"] = json!(false);
        record["supports_migration"] = json!(false);
        assert_eq!(
            serde_json::from_value::<ExecutorPlan>(record).is_ok(),
            supported
        );
    }
}

fn plan() -> Operation {
    Operation {
        version: OPERATION_VERSION,
        session_id: "run-test".into(),
        kind: OperationKind::Execute {
            program: "/bin/true".into(),
            args: vec![],
            cwd: None,
        },
        context: Context {
            revision: 0,
            principal: "agent".into(),
            scope: vec!["run".into()],
            policy: "enforce".into(),
            bindings: BTreeMap::new(),
        },
        placements: vec![],
        rules: vec![OperationDecision {
            id: "session.execute".into(),
            dimension: CapabilityDimension::Subprocess,
            target: "run-test".into(),
            action: "execute".into(),
            enforcement_plan: EnforcementPlan::default(),
        }],
    }
}

#[test]
fn execution_checkpoint_is_bound_to_its_run_encoding_and_capture_operation() {
    use pvisor_core::operation::{ExecutionCheckpoint, SnapshotRamStorage};
    let mut operation = plan();
    operation.rules.clear();
    operation.kind = OperationKind::Checkpoint {
        request_id: "save-1".into(),
        ram_storage: SnapshotRamStorage::Compressed,
    };
    operation.validate().unwrap();
    let checkpoint = ExecutionCheckpoint {
        snapshot_id: "a".repeat(64),
        store: std::env::temp_dir().join("private/snapshots"),
        source_session_id: operation.session_id.clone(),
        source_execution_id: "execution-1".into(),
        created_at_unix_ms: 1,
        ram_storage: SnapshotRamStorage::Compressed,
    };
    let observation = |checkpoint| OperationObservation {
        outcome: Outcome::success(Value::ExecutionCheckpoint { checkpoint }),
        rules: Default::default(),
        filesystem: None,
    };
    observation(checkpoint.clone())
        .validate(&operation)
        .unwrap();
    let mut suspend = operation.clone();
    suspend.kind = OperationKind::Suspend {
        request_id: "suspend-1".into(),
        ram_storage: SnapshotRamStorage::Compressed,
    };
    let encoded = serde_json::to_string(&suspend.kind).unwrap();
    assert_eq!(
        serde_json::from_str::<OperationKind>(&encoded).unwrap(),
        suspend.kind
    );
    observation(checkpoint.clone()).validate(&suspend).unwrap();
    assert!(
        serde_json::from_str::<OperationKind>(
            r#"{"op":"session.suspend","request_id":"one","ram_storage":"raw","extra":true}"#
        )
        .is_err()
    );
    for corruption in ["run", "encoding", "relative", "identity", "execution"] {
        let mut bad = checkpoint.clone();
        match corruption {
            "run" => bad.source_session_id = "other".into(),
            "encoding" => bad.ram_storage = SnapshotRamStorage::Raw,
            "relative" => bad.store = "relative".into(),
            "identity" => bad.snapshot_id = "g".repeat(64),
            "execution" => bad.source_execution_id.clear(),
            _ => unreachable!(),
        }
        assert!(
            observation(bad).validate(&operation).is_err(),
            "{corruption}"
        );
    }
    operation.kind = OperationKind::Pause;
    assert!(observation(checkpoint).validate(&operation).is_err());
    for request_id in [" ".to_owned(), "x".repeat(257)] {
        assert!(
            OperationKind::Checkpoint {
                request_id,
                ram_storage: SnapshotRamStorage::Raw
            }
            .validate()
            .is_err()
        );
    }
    assert!(
        serde_json::from_str::<OperationKind>(
            r#"{"op":"session.checkpoint","request_id":"one","ram_storage":"raw","extra":true}"#
        )
        .is_err()
    );
}

fn event(data: Fact) -> Event {
    Event {
        version: VERSION,
        id: "fact".into(),
        trace_id: "run-test".into(),
        producer: "test".into(),
        observed_at_unix_ms: 0,
        scope: vec!["run".into()],
        context: Some("context".into()),
        operation: Some("operation".into()),
        caused_by: vec![],
        level: Level::Info,
        granularity: Granularity::Operation,
        data,
    }
}

#[test]
fn removed_language_and_old_schemas_are_rejected() {
    for op in [
        "run.pause",
        "run.resume",
        "run.execute",
        "run.offload",
        "run.checkpoint",
        "run.suspend",
    ] {
        assert!(serde_json::from_value::<OperationKind>(serde_json::json!({"op":op})).is_err());
    }
    let mut legacy = serde_json::to_value(plan().kind).unwrap();
    legacy["op"] = "run.execute".into();
    assert!(serde_json::from_value::<OperationKind>(legacy).is_err());
    let mut value = serde_json::to_value(plan()).unwrap();
    for version in [1, OPERATION_VERSION + 1] {
        value["version"] = serde_json::json!(version);
        assert!(
            serde_json::from_value::<Operation>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
    }
    assert!(
        serde_json::from_str::<Value>(r#"{"run":{"state":"completed","exit_code":0}}"#).is_err()
    );
    value["version"] = serde_json::json!(OPERATION_VERSION);
    value["rewrites"] = serde_json::json!([]);
    assert!(serde_json::from_value::<Operation>(value).is_err());
    assert!(serde_json::from_str::<Fact>(r#"{"fact":"rewritten"}"#).is_err());
    assert!(serde_json::from_str::<Placement>(r#"{"placement":"mock","value":0}"#).is_err());
    assert!(serde_json::from_str::<Placement>(r#"{"placement":"deny","reason":"test"}"#).is_err());
    assert!(serde_json::from_str::<Value>(r#"{"bytes":[1]}"#).is_err());
}

#[test]
fn events_retain_operation_dispatch_and_terminal_result_contracts() {
    let plan = plan();
    for fact in [
        Fact::Requested {
            operation: plan.clone(),
        },
        Fact::Dispatched {
            backend: "process".into(),
            session_id: plan.session_id.clone(),
        },
        Fact::Completed {
            session_id: plan.session_id.clone(),
            outcome: Outcome::success(Value::Execution {
                state: ExecutionState::Completed,
                exit_code: Some(0),
            }),
            origin: Origin::Backend,
        },
    ] {
        let mut fact = event(fact);
        fact.validate().unwrap();
        assert_eq!(fact.data.domain(), "run");
        assert_eq!(
            serde_json::from_slice::<Event>(&serde_json::to_vec(&fact).unwrap()).unwrap(),
            fact
        );
        fact.to_text().unwrap();
        fact.version = VERSION - 1;
        assert!(fact.validate().is_err());
        fact.version = VERSION;
        fact.context = None;
        assert!(fact.validate().is_err());
    }
    let mut observation = OperationObservation {
        outcome: Outcome::success(Value::Execution {
            state: ExecutionState::Running,
            exit_code: None,
        }),
        rules: BTreeMap::from([("session.execute".into(), Default::default())]),
        filesystem: None,
    };
    assert!(observation.validate(&plan).is_err());
    observation.outcome = Outcome::success(Value::Execution {
        state: ExecutionState::Completed,
        exit_code: Some(0),
    });
    observation.validate(&plan).unwrap();
    observation.rules.clear();
    assert!(observation.validate(&plan).is_err());
}

proptest! {
    #[test]
    fn operation_json_preserves_identity_and_placement_order(session_id in ".{1,100}", names in prop::collection::vec("[a-z]{1,8}", 0..16)) {
        let mut plan = plan();
        plan.session_id = session_id;
        plan.placements = names.into_iter().enumerate().map(|(index, name)|
            if index % 2 == 0 { Placement::Vm { name } } else { Placement::Overlay { name } }
        ).collect();
        plan.validate().unwrap();
        let decoded: Operation = serde_json::from_slice(&serde_json::to_vec(&plan).unwrap()).unwrap();
        decoded.validate().unwrap();
        prop_assert_eq!(decoded, plan);
    }
}

#[test]
fn rewrite_preserves_identity_and_placement_is_a_separate_fact() {
    let before = plan();
    let mut after = before.clone();
    let OperationKind::Execute { args, .. } = &mut after.kind else {
        panic!("expected session.execute")
    };
    args.push("--adapted".into());
    event(Fact::Rewritten {
        before: before.clone(),
        after: Box::new(after.clone()),
    })
    .validate()
    .unwrap();
    after.session_id = "different".into();
    assert!(
        event(Fact::Rewritten {
            before: before.clone(),
            after: Box::new(after.clone())
        })
        .validate()
        .is_err()
    );
    after.session_id = before.session_id.clone();
    after.placements.push(Placement::Overlay {
        name: "stage".into(),
    });
    assert!(
        event(Fact::Rewritten {
            before,
            after: Box::new(after.clone())
        })
        .validate()
        .is_err()
    );
    event(Fact::Placed { operation: after }).validate().unwrap();
}

#[test]
fn vm_control_primitives_round_trip_and_require_matching_results() {
    use pvisor_core::operation::{VmMemory, VmState};
    for (kind, state) in [
        (OperationKind::Pause, VmState::Paused),
        (OperationKind::Resume, VmState::Running),
    ] {
        let mut operation = plan();
        operation.kind = kind;
        operation.rules.clear();
        operation.validate().unwrap();
        let decoded: Operation =
            serde_json::from_slice(&serde_json::to_vec(&operation).unwrap()).unwrap();
        assert_eq!(operation, decoded);
        let mut observation = OperationObservation {
            outcome: Outcome::success(Value::Vm {
                state,
                memory: None,
            }),
            rules: Default::default(),
            filesystem: None,
        };
        observation.validate(&operation).unwrap();
        observation.outcome = Outcome::success(Value::Vm {
            state: VmState::Offloaded,
            memory: None,
        });
        assert!(observation.validate(&operation).is_err());
    }
    let mut operation = plan();
    let backing_file = std::env::temp_dir().join("guest.ram");
    operation.kind = OperationKind::Offload {
        file: Some(backing_file.clone()),
    };
    operation.rules.clear();
    let observation = OperationObservation {
        outcome: Outcome::success(Value::Vm {
            state: VmState::Offloaded,
            memory: Some(VmMemory {
                backing_file,
                backed_bytes: 4096,
                resident_before_bytes: Some(4096),
                resident_after_bytes: Some(0),
            }),
        }),
        rules: Default::default(),
        filesystem: None,
    };
    observation.validate(&operation).unwrap();
    let decoded: Operation =
        serde_json::from_slice(&serde_json::to_vec(&operation).unwrap()).unwrap();
    assert_eq!(operation, decoded);
}

#[test]
fn vm_control_contract_rejects_bad_paths_unknown_fields_and_mismatched_states() {
    use pvisor_core::operation::{VmMemory, VmState};
    for json in [
        r#"{"op":"session.pause","file":"/ram"}"#,
        r#"{"op":"session.resume","extra":true}"#,
        r#"{"op":"session.offload","file":42}"#,
    ] {
        assert!(
            serde_json::from_str::<OperationKind>(json).is_err(),
            "{json}"
        );
    }
    for json in [
        r#"{"op":"session.offload"}"#,
        r#"{"op":"session.offload","file":null}"#,
    ] {
        assert_eq!(
            serde_json::from_str::<OperationKind>(json).unwrap(),
            OperationKind::Offload { file: None }
        );
    }
    for path in ["".to_owned(), "/".to_owned(), "x".repeat(4097)] {
        assert!(
            OperationKind::Offload {
                file: Some(path.into())
            }
            .validate()
            .is_err()
        );
    }
    let mut operation = plan();
    operation.kind = OperationKind::Pause;
    operation.rules.clear();
    let mut observation = OperationObservation {
        outcome: Outcome::success(Value::Vm {
            state: VmState::Running,
            memory: None,
        }),
        rules: Default::default(),
        filesystem: None,
    };
    assert!(observation.validate(&operation).is_err());
    operation.kind = OperationKind::Offload { file: None };
    for (path, bytes) in [("relative.ram", 4096), ("/ram", 0)] {
        observation.outcome = Outcome::success(Value::Vm {
            state: VmState::Offloaded,
            memory: Some(VmMemory {
                backing_file: path.into(),
                backed_bytes: bytes,
                resident_before_bytes: None,
                resident_after_bytes: None,
            }),
        });
        assert!(observation.validate(&operation).is_err());
    }
}
