//! Folds an ACP session's message, thought and tool call updates into chat items. Live turns and
//! a replayed history go through the same folding, so both name an item by the agent's id when it
//! gives one.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::super::model::*;
use super::super::shell;
use super::output::SCHEMA_TAG;

struct Segment {
    kind: ItemKind,
    message: Option<String>,
    item: String,
    /// A user message's text and images so far.
    text: String,
    images: usize,
    steered: bool,
}

impl Segment {
    fn new(kind: ItemKind, message: Option<String>, item: String) -> Self {
        Self {
            kind,
            message,
            item,
            text: String::new(),
            images: 0,
            steered: false,
        }
    }
}

#[derive(Default)]
pub(super) struct Transcript {
    /// The items this transcript produced since it was last cleared, as the chat holds them.
    folded: Vec<ChatItem>,
    open: Option<Segment>,
    used: HashSet<String>,
    tools: HashMap<String, Value>,
    generated: u64,
}

impl Transcript {
    pub fn take_items(&mut self) -> Vec<ChatItem> {
        self.open = None;
        self.tools.clear();
        std::mem::take(&mut self.folded)
    }

    /// The last top-level agent message since the transcript was cleared.
    pub fn last_reply(&self) -> Option<&str> {
        self.folded
            .iter()
            .rev()
            .find(|item| item.kind == ItemKind::Assistant && item.parent.is_none())
            .map(|item| item.text.as_str())
    }

    /// Starts a turn: it extends nothing from the previous one.
    pub fn clear(&mut self) {
        self.take_items();
    }

    pub fn user_chunk(&mut self, update: &Value) -> Vec<ChatEvent> {
        let content = &update["content"];
        let message = message_id(update);
        if let Some(text) = content["text"]
            .as_str()
            .filter(|text| shell::is_context(text))
        {
            let mut events = self.close();
            let row = message
                .as_deref()
                .map(|message| format!("{message}-context"));
            let id = self.unique_id(row.as_deref(), "context");
            if let Some(row) = shell::from_context(id, text) {
                events.push(self.upsert(row));
            }
            return events;
        }
        if !matches!(content["type"].as_str(), Some("text" | "image")) {
            return Vec::new();
        }
        let mut events = Vec::new();
        let mut segment = match self.open.take() {
            Some(open) if open.kind == ItemKind::User && open.message == message => open,
            previous => {
                self.open = previous;
                events = self.close();
                let id = self.unique_id(message.as_deref(), "user");
                Segment::new(ItemKind::User, message, id)
            }
        };
        match content["text"].as_str() {
            Some(text) if text.starts_with(SCHEMA_TAG) => {
                self.open = Some(segment);
                return events;
            }
            Some(text) if text.starts_with(STEER_TAG) => {
                segment.steered = true;
                self.open = Some(segment);
                return events;
            }
            Some(text) => {
                if !segment.text.is_empty() {
                    segment.text.push('\n');
                }
                segment.text.push_str(text);
            }
            None => segment.images += 1,
        }
        let text = user_display_text(&segment.text, segment.images);
        let mut item = ChatItem::new(&segment.item, ItemKind::User, text);
        if segment.steered {
            item.status = Some(STEERED.into());
        }
        self.open = Some(segment);
        events.push(self.upsert(item));
        events
    }

    /// Streams agent text or thoughts. A message's chunks after another item start a new one.
    pub fn agent_chunk(&mut self, update: &Value, kind: ItemKind) -> Vec<ChatEvent> {
        let Some(text) = update["content"]["text"].as_str() else {
            return Vec::new();
        };
        let message = message_id(update);
        if let Some(open) = &self.open {
            if open.kind == kind && open.message == message {
                let id = open.item.clone();
                if let Some(item) = self.folded.iter_mut().find(|item| item.id == id) {
                    item.text.push_str(text);
                }
                return vec![ChatEvent::Delta {
                    id,
                    field: DeltaField::Text,
                    delta: text.to_string(),
                }];
            }
        }
        let mut events = self.close();
        let prefix = if kind == ItemKind::Reasoning {
            "thought"
        } else {
            "message"
        };
        let id = self.unique_id(message.as_deref(), prefix);
        let mut item = ChatItem::new(&id, kind, text);
        if kind == ItemKind::Reasoning {
            item.status = Some("inProgress".into());
        }
        self.open = Some(Segment::new(kind, message, id));
        events.push(self.upsert(item));
        events
    }

    /// Adds or updates a tool call; an update carries only the fields that changed.
    pub fn tool_call(&mut self, update: &Value) -> Vec<ChatEvent> {
        let Some(id) = update["toolCallId"].as_str() else {
            return Vec::new();
        };
        let mut events = self.close();
        let state = self
            .tools
            .entry(id.to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        for (key, value) in update.as_object().into_iter().flatten() {
            if !value.is_null() && key != "sessionUpdate" {
                state[key] = value.clone();
            }
        }
        let item = tool_item(id, state);
        self.used.insert(id.to_string());
        events.push(self.upsert(item));
        events
    }

    /// Reserves an id the agent gave, unless an item of this session already has it.
    pub fn claim(&mut self, id: &str) -> bool {
        self.used.insert(id.to_string())
    }

    /// The todos a tool call writes, for agents that keep their plan through a tool.
    pub fn todos(&self, tool_call_id: &str) -> Option<Vec<TodoItem>> {
        let todos = self.tools.get(tool_call_id)?["rawInput"]["todos"].as_array()?;
        Some(todos.iter().filter_map(todo).collect())
    }

    /// Ends the text or thought streaming in: what comes next is a new item.
    pub fn close(&mut self) -> Vec<ChatEvent> {
        let Some(open) = self.open.take() else {
            return Vec::new();
        };
        if open.kind != ItemKind::Reasoning {
            return Vec::new();
        }
        let item = self.item(&open.item).cloned();
        item.map(|item| self.upsert(item.with_status("completed")))
            .into_iter()
            .collect()
    }

    fn item(&self, id: &str) -> Option<&ChatItem> {
        self.folded.iter().find(|item| item.id == id)
    }

    fn upsert(&mut self, item: ChatItem) -> ChatEvent {
        match self.folded.iter_mut().find(|known| known.id == item.id) {
            Some(known) => *known = item.clone(),
            None => self.folded.push(item.clone()),
        }
        ChatEvent::Upsert { item }
    }

    /// The agent's id when it gave one not used yet, else one derived from it.
    fn unique_id(&mut self, message: Option<&str>, prefix: &str) -> String {
        let base = message.map(String::from).unwrap_or_else(|| {
            self.generated += 1;
            format!("{prefix}-{}", self.generated)
        });
        let mut id = base.clone();
        let mut n = 1;
        while self.used.contains(&id) {
            n += 1;
            id = format!("{base}-{n}");
        }
        self.used.insert(id.clone());
        id
    }
}

/// The agent's id for the message an update belongs to; some agents name it in `_meta`.
fn message_id(update: &Value) -> Option<String> {
    update["messageId"]
        .as_str()
        .or_else(|| update["_meta"]["messageId"].as_str())
        .map(String::from)
}

/// The items a `session/load` replays, from the session updates it sent.
pub fn replayed_items(updates: &[Value]) -> Vec<ChatItem> {
    let mut transcript = Transcript::default();
    for update in updates {
        match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") => transcript.user_chunk(update),
            Some("agent_message_chunk") => transcript.agent_chunk(update, ItemKind::Assistant),
            Some("agent_thought_chunk") => transcript.agent_chunk(update, ItemKind::Reasoning),
            Some("tool_call" | "tool_call_update") => transcript.tool_call(update),
            _ => Vec::new(),
        };
    }
    transcript.close();
    transcript.take_items()
}

pub(super) fn todos(entries: &Value) -> Vec<TodoItem> {
    entries
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(todo)
        .collect()
}

fn todo(entry: &Value) -> Option<TodoItem> {
    Some(TodoItem {
        text: entry["content"].as_str()?.to_string(),
        status: entry["status"].as_str().unwrap_or("pending").to_string(),
    })
}

fn status(state: &Value) -> &'static str {
    match state["status"].as_str() {
        Some("completed") => "completed",
        Some("failed") => "failed",
        _ => "inProgress",
    }
}

fn text_output(state: &Value) -> Option<String> {
    let text: Vec<&str> = state["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "content")
        .filter_map(|block| block["content"]["text"].as_str())
        .collect();
    (!text.is_empty()).then(|| text.join("\n"))
}

pub(super) fn diffs(state: &Value) -> Vec<&Value> {
    state["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "diff")
        .collect()
}

pub(super) fn unified_diff(diff: &Value) -> String {
    let path = diff["path"].as_str().unwrap_or_default();
    let lines = |key: &str, sign: char| -> String {
        diff[key]
            .as_str()
            .unwrap_or_default()
            .lines()
            .map(|line| format!("{sign}{line}\n"))
            .collect()
    };
    format!(
        "--- {path}\n+++ {path}\n{}{}",
        lines("oldText", '-'),
        lines("newText", '+')
    )
}

fn location(state: &Value) -> Option<String> {
    state["locations"][0]["path"].as_str().map(String::from)
}

pub(super) fn input_detail(input: &Value) -> Option<String> {
    input
        .as_object()
        .filter(|fields| !fields.is_empty())
        .and_then(|_| serde_json::to_string_pretty(input).ok())
}

fn joined(parts: [Option<String>; 2]) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn tool_item(id: &str, state: &Value) -> ChatItem {
    let input = &state["rawInput"];
    let title = state["title"].as_str().unwrap_or("Tool");
    let output = text_output(state);
    let diffs = diffs(state);
    let kind = state["kind"].as_str().unwrap_or("other");
    let item = if kind == "execute" {
        ChatItem::new(id, ItemKind::Command, "")
            .titled(input["command"].as_str().unwrap_or(title))
            .with_detail(output)
            .with_subagent_launch()
    } else if !diffs.is_empty() || matches!(kind, "edit" | "delete" | "move") {
        let paths: Vec<String> = match diffs.is_empty() {
            true => location(state).into_iter().collect(),
            false => diffs
                .iter()
                .filter_map(|diff| diff["path"].as_str().map(String::from))
                .collect(),
        };
        let detail = match diffs.is_empty() {
            true => output,
            false => Some(diffs.iter().map(|diff| unified_diff(diff)).collect()),
        };
        let title = match paths.len() {
            0 => title.to_string(),
            1 => "Edited 1 file".to_string(),
            n => format!("Edited {n} files"),
        };
        ChatItem::new(id, ItemKind::FileChange, paths.join("\n"))
            .titled(title)
            .with_detail(detail)
    } else if input["subagent_type"].is_string() || (kind == "think" && input["prompt"].is_string())
    {
        let title = input["description"].as_str().unwrap_or(title);
        ChatItem::new(id, ItemKind::Agent, "")
            .titled(title)
            .with_detail(joined([input["prompt"].as_str().map(String::from), output]))
    } else {
        let mut item = ChatItem::new(id, ItemKind::Tool, "")
            .titled(title)
            .with_detail(joined([input_detail(input), output]));
        if kind == "read" {
            item.read_path = location(state);
        }
        item
    };
    item.with_status(status(state))
}
