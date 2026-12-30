//! Read model: Story → Turn, with call/event detail in each turn.

use serde::{Deserialize, Serialize};

use super::ids::{CallId, RootSessionId, StoryId, TurnId};

/// One agent's full narrative line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Story {
    pub story_id: StoryId,
    pub root_session_id: Option<RootSessionId>,
    pub agent_id: String,
    pub turns: Vec<Turn>,
}

/// One readable user→assistant round within a story.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub turn_id: TurnId,
    pub index: u32,
    pub kind: TurnKind,
    pub user: Option<TextBlock>,
    pub assistant: Option<TextBlock>,
    pub calls: Vec<TurnCall>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnKind {
    /// Visible user → assistant round.
    Dialogue,
    /// Agent-initiated stretch without user text on the opening request (tool loops,
    /// system-only continuations, autonomous work — not limited to tool-call rounds).
    Autonomous,
}

/// Visible text (user or assistant).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextBlock {
    pub text: String,
    pub call_id: Option<CallId>,
}

/// One call's event timeline within a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCall {
    pub call_id: CallId,
    pub events: Vec<CallPhase>,
}

/// Phase of one call within a turn (read model; distinct from [`CaptureRecord::kind`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallPhase {
    Request,
    Complete,
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_phase_serializes_snake_case() {
        let phase = CallPhase::Complete;
        let json = serde_json::to_string(&phase).unwrap();
        assert_eq!(json, "\"complete\"");
        let back: CallPhase = serde_json::from_str(&json).unwrap();
        assert_eq!(back, CallPhase::Complete);
    }

    #[test]
    fn turn_kind_requires_canonical_autonomous_name() {
        assert!(serde_json::from_str::<TurnKind>("\"tool_loop\"").is_err());
        let kind: TurnKind = serde_json::from_str("\"autonomous\"").unwrap();
        assert_eq!(kind, TurnKind::Autonomous);
    }
}
