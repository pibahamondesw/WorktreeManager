//! What automations and chat share about an agent session an automation runs, so neither depends
//! on the other: how its turns end, the requests it settled alone and the item it works on.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How a turn sent to a headless session ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnEnd {
    /// The agent finished its turn; `reply` is its last top-level message. A turn someone stopped
    /// ends with an `error`; one a steer cut is not finished, since the steer continues it.
    Completed {
        reply: Option<String>,
        error: Option<String>,
    },
    /// The agent's service refused to work, which no other turn of the agent escapes.
    Blocked(AgentBlock),
    /// The session ended before finishing the turn.
    Ended {
        code: Option<i32>,
        message: Option<String>,
    },
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    SignedOut,
    UsageLimit,
    /// The service cannot be reached or is failing. Only GitHub reports it.
    Unreachable,
}

/// Why an agent cannot take any turn until its owner signs in or its limit renews.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentBlock {
    pub kind: BlockKind,
    pub message: String,
    /// When the agent says the limit renews, in unix seconds.
    pub renews_at: Option<i64>,
}

/// A tool request an unattended session settled without anyone: denied by its rules, or resolved
/// with its default because no one answered in time.
#[derive(Clone, Debug, PartialEq)]
pub struct SettledRequest {
    /// The agent's id for the request: its tool use, or the pending request.
    pub id: String,
    pub tool: String,
    pub input: Option<Value>,
    pub allowed: bool,
    /// A question to the user rather than a tool permission; `input` holds the questions.
    pub question: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationItem {
    pub automation: String,
    pub run_id: String,
    pub item: String,
}

/// The first non-blank line of `text`, cut to `limit` characters.
pub fn truncate_to(text: &str, limit: usize) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.chars().count() <= limit {
        return line.to_string();
    }
    let cut: String = line.chars().take(limit).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::truncate_to;

    #[test]
    fn keeps_the_first_line_with_text_and_marks_what_it_cuts() {
        assert_eq!(truncate_to("\n  short  \nnext", 5), "short");
        assert_eq!(truncate_to("ñandú corre", 5), "ñandú…");
        assert_eq!(truncate_to(" \n", 5), "");
    }
}
