//! What OpenCode asks the user only over HTTP: its question tool, and the permissions of its
//! subagents, whose sessions ACP does not know. ACP already brings the permissions of the
//! conversation itself, so those are left to it.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use serde_json::{json, Value};

use super::Api;
use crate::commands::chat::acp::{HookAnswer, HookRequest, Wake};
use crate::commands::chat::{Question, QuestionOption};

const RECONNECT_DELAY: Duration = Duration::from_secs(1);
/// How many parents up a session's conversation is looked for; OpenCode denies subagents the
/// task tool, so one is enough today.
const MAX_DEPTH: usize = 4;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Permission,
    Question { count: usize },
}

#[derive(Default)]
struct State {
    session: Option<String>,
    parents: HashMap<String, Option<String>>,
    raised: HashMap<String, Kind>,
    ready: Vec<HookRequest>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct HttpRequests {
    api: Arc<Api>,
    state: Arc<Mutex<State>>,
}

impl HttpRequests {
    pub fn new(api: Arc<Api>) -> Self {
        Self {
            api,
            state: Arc::default(),
        }
    }

    /// Follows the event stream until the hooks are dropped; a later call only changes the
    /// conversation followed.
    pub fn watch(&mut self, session_id: &str, wake: Wake) {
        let mut state = lock(&self.state);
        let first = state.session.replace(session_id.to_string()).is_none();
        let (api, weak) = (self.api.clone(), Arc::downgrade(&self.state));
        first.then(|| std::thread::spawn(move || follow(&api, &weak, &wake)));
    }

    pub fn take(&mut self) -> Vec<HookRequest> {
        std::mem::take(&mut lock(&self.state).ready)
    }

    /// Replies on its own thread: the provider calls this with the chat session locked.
    pub fn answer(&mut self, id: &str, answer: HookAnswer) {
        let kind = lock(&self.state).raised.get(id).copied();
        let api = self.api.clone();
        kind.map(|kind| reply(id, kind, answer))
            .map(|(path, body)| std::thread::spawn(move || api.post(&path, &body)));
    }
}

/// Subscribes first and then collects what is pending, so a reconnect misses nothing raised
/// while the stream was down; requests already raised are skipped.
fn follow(api: &Api, state: &Weak<Mutex<State>>, wake: &Wake) {
    while state.strong_count() > 0 {
        if let Ok(stream) = api.open("/event") {
            for (path, kind) in [("/permission", "permission"), ("/question", "question")] {
                let pending = api.get(path, &[]).unwrap_or_default();
                for request in pending.as_array().into_iter().flatten() {
                    consider(api, state, wake, kind, request);
                }
            }
            let events = BufReader::new(stream)
                .lines()
                .map_while(Result::ok)
                .filter_map(|line| {
                    serde_json::from_str::<Value>(line.strip_prefix("data: ")?).ok()
                });
            for event in events {
                match event["type"].as_str() {
                    Some("permission.asked") => {
                        consider(api, state, wake, "permission", &event["properties"])
                    }
                    Some("question.asked") => {
                        consider(api, state, wake, "question", &event["properties"])
                    }
                    Some("permission.replied" | "question.replied" | "question.rejected") => {
                        settled(state, wake, &event["properties"])
                    }
                    _ => {}
                }
            }
        }
        std::thread::sleep(RECONNECT_DELAY);
    }
}

fn consider(api: &Api, state: &Weak<Mutex<State>>, wake: &Wake, kind: &str, request: &Value) {
    let (Some(id), Some(session), Some(state)) = (
        request["id"].as_str(),
        request["sessionID"].as_str(),
        state.upgrade(),
    ) else {
        return;
    };
    let (own, seen) = {
        let state = lock(&state);
        let own = state.session.as_deref() == Some(session);
        (own, state.raised.contains_key(id))
    };
    let bridged_by_acp = own && kind == "permission";
    if seen || bridged_by_acp || !(own || in_conversation(api, &state, session)) {
        return;
    }
    let (kind, hook) = match kind {
        "permission" => (
            Kind::Permission,
            HookRequest::Permission {
                id: id.to_string(),
                request: acp_permission(request),
            },
        ),
        _ => {
            let questions = questions(request);
            let count = questions.len();
            let id = id.to_string();
            (
                Kind::Question { count },
                HookRequest::Question { id, questions },
            )
        }
    };
    let mut state = lock(&state);
    if state.raised.insert(id.to_string(), kind).is_none() {
        state.ready.push(hook);
        wake.wake();
    }
}

/// A reject also rejects the session's other requests, and an `always` settles those its rule
/// covers; their cards go away unanswered. One the user answered is already gone.
fn settled(state: &Weak<Mutex<State>>, wake: &Wake, properties: &Value) {
    let (Some(id), Some(state)) = (properties["requestID"].as_str(), state.upgrade()) else {
        return;
    };
    let mut state = lock(&state);
    if state.raised.contains_key(id) {
        let id = id.to_string();
        state.ready.push(HookRequest::Withdrawn { id });
        wake.wake();
    }
}

/// Whether `session` is a subagent of the conversation followed, however deep. Parents never
/// change, so each is asked for once; a failed lookup is not remembered.
fn in_conversation(api: &Api, state: &Mutex<State>, session: &str) -> bool {
    let followed = lock(state).session.clone();
    std::iter::successors(parent(api, state, session), |current| {
        parent(api, state, current)
    })
    .take(MAX_DEPTH)
    .any(|ancestor| Some(&ancestor) == followed.as_ref())
}

fn parent(api: &Api, state: &Mutex<State>, session: &str) -> Option<String> {
    if let Some(parent) = lock(state).parents.get(session) {
        return parent.clone();
    }
    let info = api.get(&format!("/session/{session}"), &[]).ok()?;
    let parent = info["parentID"].as_str().map(String::from);
    lock(state)
        .parents
        .insert(session.to_string(), parent.clone());
    parent
}

/// The request in the shape of ACP `session/request_permission`, with the options OpenCode's
/// own ACP bridge offers, which are also the replies its HTTP API takes.
pub(super) fn acp_permission(request: &Value) -> Value {
    let permission = request["permission"].as_str().unwrap_or("tool");
    let metadata = &request["metadata"];
    let command = metadata["command"]
        .as_str()
        .filter(|_| permission == "bash");
    let patterns: Vec<&str> = request["patterns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let title = match command {
        Some(command) => command.to_string(),
        None if patterns.is_empty() => permission.to_string(),
        None => format!("{permission} {}", patterns.join(", ")),
    };
    json!({
        "sessionId": request["sessionID"],
        "toolCall": {
            "toolCallId": request["tool"]["callID"].as_str().or(request["id"].as_str()),
            "title": title,
            "kind": if command.is_some() { "execute" } else { "other" },
            "rawInput": metadata,
        },
        "options": [
            { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
            { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
            { "optionId": "reject", "kind": "reject_once", "name": "Reject" },
        ],
    })
}

/// Each question is keyed by its position, the order OpenCode takes the answers in.
fn questions(request: &Value) -> Vec<Question> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    request["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, question)| Question {
            id: index.to_string(),
            header: text(&question["header"]),
            question: text(&question["question"]),
            options: question["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|option| QuestionOption {
                    label: text(&option["label"]),
                    description: option["description"].as_str().map(String::from),
                })
                .collect(),
            allow_other: question["custom"] != false,
            multi_select: question["multiple"] == true,
            secret: false,
        })
        .collect()
}

/// The route and body that give `answer`; anything but a picked option or answers rejects.
pub(super) fn reply(id: &str, kind: Kind, answer: HookAnswer) -> (String, Value) {
    match (kind, answer) {
        (Kind::Question { count }, HookAnswer::Question(Some(answers))) => {
            let ordered: Vec<Vec<String>> = (0..count)
                .map(|index| answers.get(&index.to_string()).cloned().unwrap_or_default())
                .collect();
            (
                format!("/question/{id}/reply"),
                json!({ "answers": ordered }),
            )
        }
        (Kind::Question { .. }, _) => (format!("/question/{id}/reject"), json!({})),
        (Kind::Permission, answer) => {
            let picked = match answer {
                HookAnswer::Permission(Some(option)) => option,
                _ => "reject".to_string(),
            };
            (
                format!("/permission/{id}/reply"),
                json!({ "reply": picked }),
            )
        }
    }
}
