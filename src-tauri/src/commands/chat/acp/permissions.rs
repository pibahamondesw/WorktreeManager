//! Requests for the user: ACP `session/request_permission`, and the approvals and questions an
//! adapter's hooks report from outside ACP. Decisions name the option's kind, so an answer given
//! without seeing the agent's options, like an unattended default, maps onto them; an option of
//! another kind keeps its own id, prefixed so it never takes those names.

use serde_json::{json, Value};

use super::super::model::*;
use super::transcript::{diffs, input_detail, unified_diff};
use super::HookAnswer;

pub(super) const ALLOW: &str = "allow";
pub(super) const DENY: &str = "deny";

pub(super) enum Asker {
    /// The JSON-RPC id of the agent's request.
    Agent(Value),
    Hook(String),
}

impl Asker {
    pub fn key(&self) -> String {
        match self {
            Self::Agent(id) => format!("agent-{id}"),
            Self::Hook(id) => format!("hook-{id}"),
        }
    }
}

pub(super) struct AgentOption {
    decision: String,
    id: String,
    kind: String,
}

pub(super) enum Ask {
    Permission(Vec<AgentOption>),
    Question,
}

pub(super) struct Asked {
    pub from: Asker,
    pub ask: Ask,
}

impl Asked {
    /// A decision the agent did not offer, such as an unattended allow without an allow-once
    /// option, rejects once; without that option the request is cancelled, so no one's answer
    /// becomes a lasting rule.
    pub fn answer(&self, response: &ChatResponse) -> HookAnswer {
        match &self.ask {
            Ask::Permission(options) => {
                let decision = response.decision.as_deref().unwrap_or(DENY);
                let picked = options.iter().find(|option| option.decision == decision);
                let reject_once = || options.iter().find(|option| option.kind == "reject_once");
                HookAnswer::Permission(picked.or_else(reject_once).map(|option| option.id.clone()))
            }
            Ask::Question => HookAnswer::Question(
                (response.decision.as_deref() != Some(DENY) && !response.answers.is_empty())
                    .then(|| response.answers.clone()),
            ),
        }
    }

    pub fn cancelled(&self) -> HookAnswer {
        match self.ask {
            Ask::Permission(_) => HookAnswer::Permission(None),
            Ask::Question => HookAnswer::Question(None),
        }
    }
}

fn decision_id(kind: &str) -> Option<&'static str> {
    match kind {
        "allow_once" => Some(ALLOW),
        "allow_always" => Some("allowAlways"),
        "reject_once" => Some(DENY),
        "reject_always" => Some("denyAlways"),
        _ => None,
    }
}

/// `params` as ACP `session/request_permission` sends them.
/// Without `lasting`, options that allow from then on are left out: an agent such as OpenCode
/// checks them after a session's rules, so they would override its denials.
pub(super) fn permission(params: &Value, lasting: bool) -> (PendingRequest, Ask) {
    let mut options: Vec<AgentOption> = Vec::new();
    let mut decisions = Vec::new();
    for option in params["options"].as_array().into_iter().flatten() {
        let (Some(id), kind) = (option["optionId"].as_str(), option["kind"].as_str()) else {
            continue;
        };
        let kind = kind.unwrap_or_default();
        if !lasting && kind == "allow_always" {
            continue;
        }
        let decision = decision_id(kind)
            .filter(|decision| !options.iter().any(|known| known.decision == *decision))
            .map_or_else(|| format!("option:{id}"), String::from);
        decisions.push(Decision::new(
            &decision,
            option["name"].as_str().unwrap_or(id),
        ));
        options.push(AgentOption {
            decision,
            id: id.into(),
            kind: kind.into(),
        });
    }
    let tool = &params["toolCall"];
    let input = &tool["rawInput"];
    let changes = diffs(tool);
    let (title, detail, format) = match tool["kind"].as_str() {
        Some("execute") => (
            "Run command".to_string(),
            input["command"]
                .as_str()
                .map(|command| format!("$ {command}")),
            DetailFormat::Text,
        ),
        _ if !changes.is_empty() => (
            "Apply file changes".to_string(),
            Some(changes.iter().map(|diff| unified_diff(diff)).collect()),
            DetailFormat::Diff,
        ),
        _ => (
            format!("Allow {}?", tool["title"].as_str().unwrap_or("this tool")),
            input_detail(input),
            DetailFormat::Text,
        ),
    };
    let request = PendingRequest {
        id: String::new(),
        title,
        detail,
        format,
        kind: PendingKind::Approval {
            decisions,
            feedback: false,
            editable_plan: false,
        },
    };
    (request, Ask::Permission(options))
}

pub(super) fn question(questions: Vec<Question>) -> (PendingRequest, Ask) {
    let request = PendingRequest {
        id: String::new(),
        title: "The agent has a question".into(),
        detail: None,
        format: DetailFormat::Text,
        kind: PendingKind::Question { questions },
    };
    (request, Ask::Question)
}

pub(super) fn agent_reply(id: Value, answer: HookAnswer) -> Value {
    let outcome = match answer {
        HookAnswer::Permission(Some(option)) => {
            json!({ "outcome": "selected", "optionId": option })
        }
        _ => json!({ "outcome": "cancelled" }),
    };
    json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": outcome } })
}
