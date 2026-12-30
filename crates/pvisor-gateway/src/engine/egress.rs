//! Read-path: rebuild [`Story`] from persisted records and extract dialogue projections.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use anyhow::Result;
use pvisor_core::trace::TraceFile;

use super::story::{RootSessionId, Story, StoryId, TurnKind, TurnMachine};
use crate::record::CaptureRecord;
use crate::session::storage::CaptureRoute;

pub(super) fn recorded_story(file: &TraceFile, context: super::StoryContext) -> Result<Story> {
    let mut seen = HashSet::new();
    let mut turns = TurnMachine::with_context(
        context.story_id.clone(),
        context.agent_id,
        context.root_session_id.clone(),
    );
    file.visit(|record| {
        let event = record.event;
        if !crate::record::is_capture_event(&event) {
            return Ok(());
        }
        let data = crate::record::capture_observation(&event)?;
        if data.story.story_id == context.story_id
            && data.story.root_session_id == context.root_session_id
            && seen.insert(event.id.clone())
        {
            turns.apply_record(&CaptureRecord::from_observation(&event, data));
        }
        Ok(())
    })?;
    Ok(turns.snapshot())
}

/// Rebuild in-memory story state by replaying persisted records (offline egress).
fn rebuild_story_from_records(
    story_id: StoryId,
    agent_id: impl Into<String>,
    root_session_id: Option<RootSessionId>,
    records: &[CaptureRecord],
) -> Story {
    TurnMachine::replay_records(story_id, agent_id, root_session_id, records).snapshot()
}

/// Rebuild one session's story from its recorded events.
pub fn rebuild_session_story(
    session_id: &str,
    root_session: &str,
    records: &[CaptureRecord],
) -> Story {
    let route = CaptureRoute::for_replay_stem(root_session, session_id);
    let agent_id = records
        .iter()
        .find_map(|r| r.agent_id.clone())
        .unwrap_or_else(|| "unknown".into());
    let story_id = StoryId::from_seq_key(route.seq_key());
    let root_session_id = route.root_session.clone().map(RootSessionId);
    rebuild_story_from_records(story_id, agent_id, root_session_id, records)
}

/// Visible call ids from the story read model.
pub fn story_call_ids(story: &Story) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for turn in &story.turns {
        if let Some(user) = &turn.user
            && let Some(call_id) = &user.call_id
        {
            ids.insert(call_id.as_str().to_string());
        }
        if let Some(assistant) = &turn.assistant
            && let Some(call_id) = &assistant.call_id
        {
            ids.insert(call_id.as_str().to_string());
        }
        for call in &turn.calls {
            ids.insert(call.call_id.as_str().to_string());
        }
    }
    ids
}

/// Read a closed trace into dialogue projections.
pub fn read_capture_records(path: &Path) -> Result<Vec<CaptureRecord>> {
    TraceFile::read(path)?
        .into_iter()
        .filter(|record| crate::record::is_capture_event(&record.event))
        .map(|record| CaptureRecord::from_event(&record.event, record.position.offset))
        .collect()
}

/// Count user-visible dialogue turns (Dialogue kind with user text).
pub fn story_user_turn_count(story: &Story) -> u64 {
    story
        .turns
        .iter()
        .filter(|t| t.kind == TurnKind::Dialogue && t.user.is_some())
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Call;
    use crate::config::CaptureLevel;
    use crate::sink::{llm_request_summary_record, llm_response_record_with_content};

    fn sample_call(id: &str) -> Call {
        Call {
            call_id: id.into(),
            trace_id: "t".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn rebuild_story_counts_dialogue_turns() {
        let call = sample_call("c1");
        let req = llm_request_summary_record(
            Some("run".into()),
            Some("agent".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat",
                provider: "openai",
                user_content: Some("hi".into()),
                forward_to: None,
                body_json: None,
            },
            &call,
            CaptureLevel::Dialogue,
        );
        let resp = llm_response_record_with_content(
            Some("run".into()),
            Some("agent".into()),
            crate::sink::LlmResponseContent {
                status: 200,
                payload: &serde_json::json!({}),
                streaming: false,
                assistant_content: Some("ok".into()),
            },
            &call,
            CaptureLevel::Dialogue,
        );
        let story = rebuild_session_story("run", "run", &[req, resp]);
        assert_eq!(story_user_turn_count(&story), 1);
        assert!(story_call_ids(&story).contains("c1"));
    }

    #[test]
    fn rebuild_multi_turn_session_story() {
        let mut records = Vec::new();
        for (i, text) in [("c1", "first"), ("c2", "second")] {
            let call = sample_call(i);
            records.push(llm_request_summary_record(
                Some("run".into()),
                Some("agent".into()),
                crate::sink::LlmRequestSummary {
                    model: "m",
                    path: "/v1/chat/completions",
                    body_bytes: 10,
                    protocol: "chat",
                    provider: "openai",
                    user_content: Some(text.into()),
                    forward_to: None,
                    body_json: None,
                },
                &call,
                CaptureLevel::Dialogue,
            ));
            records.push(llm_response_record_with_content(
                Some("run".into()),
                Some("agent".into()),
                crate::sink::LlmResponseContent {
                    status: 200,
                    payload: &serde_json::json!({}),
                    streaming: false,
                    assistant_content: Some(format!("reply-{text}")),
                },
                &call,
                CaptureLevel::Dialogue,
            ));
        }
        let story = rebuild_session_story("run", "run", &records);
        assert_eq!(story_user_turn_count(&story), 2);
        assert_eq!(story.turns.len(), 2);
        assert_eq!(story_call_ids(&story).len(), 2);
    }

    #[test]
    fn subagent_session_uses_root_scoped_story_id() {
        let call = sample_call("c1");
        let req = llm_request_summary_record(
            Some("agent-sub".into()),
            Some("agent".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat",
                provider: "openai",
                user_content: Some("sub".into()),
                forward_to: None,
                body_json: None,
            },
            &call,
            CaptureLevel::Dialogue,
        );
        let story = rebuild_session_story("agent-sub", "run-root", &[req]);
        assert_eq!(story.story_id.as_str(), "run-root|agent-sub");
        assert_eq!(
            story.root_session_id.as_ref().map(|r| r.as_str()),
            Some("run-root")
        );
    }

    #[test]
    fn story_user_turn_count_ignores_autonomous_turn() {
        let call = sample_call("tool-only");
        let req = llm_request_summary_record(
            Some("run".into()),
            Some("agent".into()),
            crate::sink::LlmRequestSummary {
                model: "m",
                path: "/v1/chat/completions",
                body_bytes: 10,
                protocol: "chat",
                provider: "openai",
                user_content: None,
                forward_to: None,
                body_json: None,
            },
            &call,
            CaptureLevel::Dialogue,
        );
        let story = rebuild_session_story("run", "run", &[req]);
        assert_eq!(story.turns.len(), 1);
        assert_eq!(story.turns[0].kind, TurnKind::Autonomous);
        assert_eq!(story_user_turn_count(&story), 0);
    }
}

#[cfg(test)]
mod journal_tests {
    #[test]
    fn legacy_jsonl_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.jsonl");
        let old = r#"{"seq":7,"source":"gateway","kind":"llm.request","timestamp_unix_ms":123,"payload":{"user_content":"old"}}"#;
        std::fs::write(&path, format!("{old}\n")).unwrap();
        assert!(super::read_capture_records(&path).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), format!("{old}\n"));
    }
}
