use proptest::prelude::*;
use pvisor_core::{
    ControlController, ControlDecision, ControlReason, ControlRequest, ModelAccessPolicy,
    ModelCallRequest,
};

struct Controller(ControlDecision);

impl ControlController for Controller {
    fn authorize(&self, _: ControlRequest<'_>) -> ControlDecision {
        self.0
    }
}

proptest! {
    #[test]
    fn every_model_decision_is_checked_independently(actions in prop::collection::vec(0u8..6, 1..64)) {
        let policy = ModelAccessPolicy::default();
        let request = ModelCallRequest {
            session_id: None,
            execution_id: None,
            call_id: "test".into(),
            client_model: "test".into(),
            upstream_model: "test".into(),
            provider: "test".into(),
            protocol: "test".into(),
            upstream_host: "unused.invalid".into(),
        };
        for action in actions {
            let answer = match action {
                0 => ControlDecision::allowed(ControlReason::ModelAllowed),
                1 => ControlDecision::denied(ControlReason::ModelNotAllowed),
                2 => ControlDecision::denied(ControlReason::ProviderNotAllowed),
                3 => ControlDecision::allowed(ControlReason::ModelNotAllowed),
                4 => ControlDecision::allowed(ControlReason::TrustedLocal),
                _ => ControlDecision::denied(ControlReason::ModelAllowed),
            };
            let result = ControlRequest::Model {policy: &policy, request: &request}.decide(&Controller(answer));
            if action < 3 {
                prop_assert_eq!(result.unwrap(), answer);
            } else {
                prop_assert!(result.is_err());
            }
        }
    }
}
