//! On-demand dialogue projection of committed capture records.

use std::collections::HashMap;

#[cfg(test)]
use serde_json::json;

use super::ids::{CallId, StoryId, TurnId};
use super::model::{CallPhase, Story, TextBlock, Turn, TurnCall, TurnKind};
use crate::record::{CaptureRecord, CaptureRecordExt};

/// Temporary turn index for one read.
#[derive(Debug)]
pub struct TurnMachine {
    story_id: StoryId,
    agent_id: String,
    root_session_id: Option<super::ids::RootSessionId>,
    turns: Vec<Turn>,
    call_turns: HashMap<CallId, usize>,
}

impl TurnMachine {
    #[cfg(test)]
    fn new(story_id: StoryId) -> Self {
        Self::with_context(story_id, "", None)
    }

    pub fn with_context(
        story_id: StoryId,
        agent_id: impl Into<String>,
        root_session_id: Option<super::ids::RootSessionId>,
    ) -> Self {
        Self {
            story_id,
            agent_id: agent_id.into(),
            root_session_id,
            turns: Vec::new(),
            call_turns: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    /// Build a read-model snapshot of the in-memory story state.
    pub fn snapshot(self) -> Story {
        Story {
            story_id: self.story_id,
            root_session_id: self.root_session_id,
            agent_id: self.agent_id,
            turns: self.turns,
        }
    }

    /// Replay persisted records into a fresh turn machine (offline egress).
    pub fn replay_records(
        story_id: StoryId,
        agent_id: impl Into<String>,
        root_session_id: Option<super::ids::RootSessionId>,
        records: &[CaptureRecord],
    ) -> Self {
        let mut tm = Self::with_context(story_id, agent_id, root_session_id);
        for rec in records {
            tm.apply_record(rec);
        }
        tm
    }

    pub(crate) fn apply_record(&mut self, rec: &CaptureRecord) {
        let phase = match rec.kind.as_str() {
            "llm.request" => CallPhase::Request,
            "llm.response" | "llm.response.stream" => CallPhase::Complete,
            "llm.call.cancelled" => CallPhase::Cancel,
            _ => return,
        };
        let call_id = CallId::new(rec.call_id.as_deref().unwrap_or("unknown"));
        if phase == CallPhase::Request && !rec.is_internal_llm_request() {
            let user = rec.visible_user_text().map(|text| TextBlock {
                text,
                call_id: Some(call_id.clone()),
            });
            if user.is_some() || self.turns.is_empty() {
                let index = self.turns.len() as u32;
                self.turns.push(Turn {
                    turn_id: TurnId::new(&self.story_id, index),
                    index,
                    kind: if user.is_some() {
                        TurnKind::Dialogue
                    } else {
                        TurnKind::Autonomous
                    },
                    user,
                    assistant: None,
                    calls: Vec::new(),
                });
            }
        }
        let Some(active) = self.turns.len().checked_sub(1) else {
            return;
        };
        // A late completion belongs to its original request, not the newest user turn.
        let index = if phase == CallPhase::Request {
            active
        } else {
            self.call_turns.get(&call_id).copied().unwrap_or(active)
        };
        let turn = &mut self.turns[index];
        if let Some(call) = turn.calls.iter_mut().find(|call| call.call_id == call_id) {
            if !call.events.contains(&phase) {
                call.events.push(phase);
            }
        } else {
            turn.calls.push(TurnCall {
                call_id: call_id.clone(),
                events: vec![phase],
            });
        }
        if phase == CallPhase::Complete
            && let Some(text) = rec.visible_assistant_text()
        {
            turn.assistant = Some(TextBlock {
                text,
                call_id: Some(call_id.clone()),
            });
        }
        self.call_turns.insert(call_id, index);
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::CallPhase;
    use super::*;
    use crate::config::CaptureLevel;
    use crate::sink::{llm_request_summary_record, llm_response_record_with_content};

    use crate::Call;

    fn sample_call(id: &str) -> Call {
        Call {
            call_id: id.into(),
            trace_id: "t".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn opens_turn_on_visible_user_request() {
        let story_id = StoryId::new("run|main");
        let mut tm = TurnMachine::new(story_id);
        let call = sample_call("c1");
        let rec = llm_request_summary_record(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat_completions",
                provider: "openai",
                user_content: Some("hello".into()),
                forward_to: None,
                body_json: None,
            },
            &call,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&rec);
        assert_eq!(tm.turns()[0].turn_id.as_str(), "run|main#turn-0");
        assert_eq!(tm.turns().len(), 1);
        assert_eq!(tm.turns()[0].kind, TurnKind::Dialogue);
        assert_eq!(tm.turns()[0].user.as_ref().unwrap().text, "hello");
        assert!(rec.payload.get("turn_id").is_none());
    }

    #[test]
    fn attaches_assistant_to_active_turn() {
        let story_id = StoryId::new("run|main");
        let mut tm = TurnMachine::new(story_id);
        let call = sample_call("c1");
        let req = llm_request_summary_record(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat_completions",
                provider: "openai",
                user_content: Some("hi".into()),
                forward_to: None,
                body_json: None,
            },
            &call,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&req);

        let resp = llm_response_record_with_content(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmResponseContent {
                status: 200,
                payload: &json!({}),
                streaming: false,
                assistant_content: Some("ok".into()),
            },
            &call,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&resp);
        assert_eq!(tm.turns()[0].assistant.as_ref().unwrap().text, "ok");
    }

    #[test]
    fn internal_request_does_not_overwrite_dialogue_kind() {
        let story_id = StoryId::new("run|main");
        let mut tm = TurnMachine::new(story_id);
        let user_call = sample_call("c-user");
        let user_req = llm_request_summary_record(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat_completions",
                provider: "openai",
                user_content: Some("hello".into()),
                forward_to: None,
                body_json: None,
            },
            &user_call,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&user_req);
        assert_eq!(tm.turns()[0].kind, TurnKind::Dialogue);

        let internal_call = sample_call("c-internal");
        let internal_req = llm_request_summary_record(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/messages/count_tokens",
                body_bytes: 10,
                protocol: "count_tokens",
                provider: "openai",
                user_content: None,
                forward_to: None,
                body_json: None,
            },
            &internal_call,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&internal_req);

        assert_eq!(tm.turns().len(), 1);
        assert_eq!(tm.turns()[0].kind, TurnKind::Dialogue);
        assert_eq!(tm.turns()[0].calls.len(), 2);
    }

    #[test]
    fn snapshot_reflects_turns() {
        let story_id = StoryId::new("run|main");
        let mut tm = TurnMachine::with_context(story_id.clone(), "agent-1", None);
        let call = sample_call("c1");
        let rec = llm_request_summary_record(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat_completions",
                provider: "openai",
                user_content: Some("hi".into()),
                forward_to: None,
                body_json: None,
            },
            &call,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&rec);
        let snap = tm.snapshot();
        assert_eq!(snap.story_id, story_id);
        assert_eq!(snap.agent_id, "agent-1");
        assert_eq!(snap.turns.len(), 1);
    }

    #[test]
    fn replay_records_matches_incremental_observe() {
        let story_id = StoryId::new("run|main");
        let mut live = TurnMachine::with_context(story_id.clone(), "agent-1", None);
        let mut records = Vec::new();

        for (id, text) in [("c1", "one"), ("c2", "two")] {
            let call = sample_call(id);
            let req = llm_request_summary_record(
                Some("s".into()),
                Some("a".into()),
                crate::sink::LlmRequestSummary {
                    model: "m",
                    path: "/v1/chat/completions",
                    body_bytes: 10,
                    protocol: "chat_completions",
                    provider: "openai",
                    user_content: Some(text.into()),
                    forward_to: None,
                    body_json: None,
                },
                &call,
                CaptureLevel::Dialogue,
            );
            live.apply_record(&req);
            records.push(req);

            let resp = llm_response_record_with_content(
                Some("s".into()),
                Some("a".into()),
                crate::sink::LlmResponseContent {
                    status: 200,
                    payload: &json!({}),
                    streaming: false,
                    assistant_content: Some(format!("ok-{text}")),
                },
                &call,
                CaptureLevel::Dialogue,
            );
            live.apply_record(&resp);
            records.push(resp);
        }

        let replayed =
            TurnMachine::replay_records(story_id.clone(), "agent-1", None, &records).snapshot();
        assert_eq!(replayed, live.snapshot());
    }

    #[test]
    fn cancel_records_call_phase() {
        let story_id = StoryId::new("run|main");
        let mut tm = TurnMachine::new(story_id);
        let call = sample_call("c1");
        let req = llm_request_summary_record(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat_completions",
                provider: "openai",
                user_content: Some("hi".into()),
                forward_to: None,
                body_json: None,
            },
            &call,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&req);

        let mut cancel = llm_response_record_with_content(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmResponseContent {
                status: 499,
                payload: &json!({ "cancelled": true }),
                streaming: true,
                assistant_content: None,
            },
            &call,
            CaptureLevel::Dialogue,
        );
        cancel.kind = "llm.call.cancelled".into();
        tm.apply_record(&cancel);

        let phases = &tm.turns()[0].calls[0].events;
        assert!(phases.contains(&CallPhase::Request));
        assert!(phases.contains(&CallPhase::Cancel));
    }

    #[test]
    fn response_for_overlapping_call_attaches_to_original_turn() {
        let story_id = StoryId::new("run|main");
        let mut tm = TurnMachine::new(story_id);
        let call_a = sample_call("call-a");
        let call_b = sample_call("call-b");

        let req_a = llm_request_summary_record(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat_completions",
                provider: "openai",
                user_content: Some("first".into()),
                forward_to: None,
                body_json: None,
            },
            &call_a,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&req_a);

        let req_b = llm_request_summary_record(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat_completions",
                provider: "openai",
                user_content: Some("second".into()),
                forward_to: None,
                body_json: None,
            },
            &call_b,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&req_b);

        let resp_a = llm_response_record_with_content(
            Some("s".into()),
            Some("a".into()),
            crate::sink::LlmResponseContent {
                status: 200,
                payload: &json!({}),
                streaming: false,
                assistant_content: Some("reply to first".into()),
            },
            &call_a,
            CaptureLevel::Dialogue,
        );
        tm.apply_record(&resp_a);

        assert_eq!(tm.turns()[0].index, 0);
        assert_eq!(
            tm.turns()[0].assistant.as_ref().map(|b| b.text.as_str()),
            Some("reply to first")
        );
        assert!(tm.turns()[1].assistant.is_none());
    }
}
