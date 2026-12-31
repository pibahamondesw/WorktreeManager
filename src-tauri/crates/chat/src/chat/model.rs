//! Provider-neutral chat model shared by the Rust session and the webview. Providers translate
//! their protocol into `ChatEvent`s; the session folds them into a `ChatSnapshot` with `apply` so
//! a pane attaching later gets the same state the live stream produced.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::permission::PendingDefault;
use wtm_base::agent_session::BlockKind;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChatStatus {
    Starting,
    Idle,
    Busy,
    /// Its agent was stopped while idle; the next message runs it again on the same conversation.
    Suspended,
    Exited {
        code: Option<i32>,
    },
    Failed {
        message: String,
    },
}

impl ChatStatus {
    /// Its agent runs.
    pub fn is_live(&self) -> bool {
        self.is_open() && *self != ChatStatus::Suspended
    }

    /// The chat goes on, whether its agent runs or is suspended.
    pub fn is_open(&self) -> bool {
        !matches!(self, ChatStatus::Exited { .. } | ChatStatus::Failed { .. })
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, ChatStatus::Idle | ChatStatus::Suspended)
    }

    pub fn turn_in_progress(&self) -> bool {
        matches!(self, ChatStatus::Starting | ChatStatus::Busy)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ItemKind {
    User,
    Assistant,
    Reasoning,
    Command,
    FileChange,
    Tool,
    Error,
    Notice,
    Review,
    /// Where a conversation continues in another agent, after the items carried from it.
    Handoff,
    /// A subagent run; its steps are the items whose `parent` is this item's id.
    Agent,
    /// Questions the agent asked the user, with the answers once given.
    Question,
    /// What a finished turn took: its `duration_ms` and `cost_usd`.
    TurnSummary,
    /// A command the user ran from the composer; the agent reads it with their next message.
    Shell,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CommandActivity {
    Read { paths: Vec<String> },
    Search,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatItem {
    pub id: String,
    pub kind: ItemKind,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Bytes in the full `detail` when the pane receives only its end, or none of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_activity: Option<CommandActivity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Estimated at API list prices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// The agent whose conversation this item was carried from; read-only in this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The subagent run this item is a step of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<AskedQuestion>,
    /// When the usage limit that stopped the turn renews, in unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_resets_at: Option<i64>,
    /// The chat a `wtm task chat --subagent` command started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_launch: Option<SubagentLaunch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Saved copies of the images a user message sent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

/// A chat another task's agent runs for this conversation, as `wtm task chat --subagent` prints it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentLaunch {
    pub task_id: String,
    pub agent: String,
    pub tab: String,
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

fn subagent_launch(output: &str) -> Option<SubagentLaunch> {
    output.lines().rev().find_map(|line| {
        let line = line.trim();
        if !line.starts_with('{') {
            return None;
        }
        let response: Value = serde_json::from_str(line).ok()?;
        let data = &response["data"];
        if response["ok"] != true || data["subagent"] != true {
            return None;
        }
        serde_json::from_value(data.clone()).ok()
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskedQuestion {
    pub header: String,
    pub question: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
}

impl ChatItem {
    pub fn new(id: impl Into<String>, kind: ItemKind, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind,
            text: text.into(),
            title: None,
            detail: None,
            detail_length: None,
            command_activity: None,
            read_path: None,
            status: None,
            checkpoint: None,
            duration_ms: None,
            cost_usd: None,
            origin: None,
            parent: None,
            questions: Vec::new(),
            limit_resets_at: None,
            subagent_launch: None,
            exit_code: None,
            images: Vec::new(),
        }
    }

    pub fn titled(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail.filter(|detail| !detail.is_empty());
        self
    }

    /// None when the agent reported neither how long the turn took nor what it cost.
    pub fn turn_summary(duration_ms: Option<u64>, cost_usd: Option<f64>) -> Option<Self> {
        if duration_ms.is_none() && cost_usd.is_none() {
            return None;
        }
        let id = format!("turn-summary-{}", uuid::Uuid::new_v4());
        let mut item = Self::new(id, ItemKind::TurnSummary, "");
        item.duration_ms = duration_ms;
        item.cost_usd = cost_usd;
        Some(item)
    }

    /// Marks where a turn was stopped before it finished.
    pub fn interrupted(id: impl Into<String>) -> Self {
        Self::new(id, ItemKind::Notice, INTERRUPTED_NOTICE)
    }

    pub fn with_images(mut self, images: &[PathBuf]) -> Self {
        self.images = images
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        self
    }

    pub fn with_status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }

    pub fn with_limit_resets_at(mut self, resets_at: Option<i64>) -> Self {
        self.limit_resets_at = resets_at;
        self
    }

    /// Reads from a command's output the chat it started with `wtm task chat --subagent`.
    pub fn with_subagent_launch(mut self) -> Self {
        self.subagent_launch = self.detail.as_deref().and_then(subagent_launch);
        self
    }

    pub fn with_parent(mut self, parent: Option<&str>) -> Self {
        self.parent = parent.map(String::from);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub id: String,
    pub label: String,
}

impl Decision {
    pub fn new(id: &str, label: &str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<QuestionOption>,
    pub allow_other: bool,
    pub multi_select: bool,
    pub secret: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PendingKind {
    Approval {
        decisions: Vec<Decision>,
        feedback: bool,
        #[serde(rename = "editablePlan")]
        editable_plan: bool,
    },
    Question {
        questions: Vec<Question>,
    },
    Elicitation {
        #[serde(rename = "serverName")]
        server_name: String,
        #[serde(flatten)]
        elicitation: Elicitation,
    },
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode")]
pub enum Elicitation {
    #[serde(rename = "form", alias = "openai/form", alias = "openaiForm")]
    Form {
        #[serde(rename = "requestedSchema")]
        requested_schema: serde_json::Value,
    },
    #[serde(rename = "url")]
    Url {
        url: String,
        #[serde(rename = "elicitationId")]
        elicitation_id: String,
    },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ElicitationAction {
    Accept,
    Decline,
    Cancel,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ElicitationResponse {
    pub action: ElicitationAction,
    #[serde(default)]
    pub content: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRequest {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub format: DetailFormat,
    #[serde(flatten)]
    pub kind: PendingKind,
}

/// A request an unattended session resolved with its default because no one answered in time.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnansweredRequest {
    pub request: PendingRequest,
    pub resolution: PendingDefault,
}

/// A tool call the agent's permission rules denied without asking anyone.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionDenial {
    pub tool_use_id: String,
    pub tool: String,
    pub input: serde_json::Value,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DetailFormat {
    #[default]
    Text,
    Diff,
    Markdown,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub efforts: Vec<String>,
    pub images: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeOption {
    pub id: String,
    pub label: String,
    pub description: String,
}

impl ModeOption {
    pub fn new(id: &str, label: &str, description: &str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: description.into(),
        }
    }
}

/// What picking a slash command does. Commands the app understands open UI or call the
/// provider; everything else is sent to the agent as text.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CommandAction {
    Insert { text: String },
    Model,
    Effort,
    Mode { mode: String },
    Compact,
    Review,
    Clear,
    Status,
    Hooks,
    Mcp,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandOption {
    pub name: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    pub action: CommandAction,
}

impl CommandOption {
    pub fn new(name: &str, description: &str, action: CommandAction) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            argument_hint: None,
            action,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoItem {
    pub text: String,
    pub status: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub used: u64,
    pub max: u64,
}

/// One rate-limit window of the plan; `resets_at` is unix seconds.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    pub id: String,
    pub label: String,
    pub used_percent: f64,
    pub resets_at: Option<i64>,
}

/// The account's plan usage. `supported` is false when the installed agent cannot report it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanUsage {
    pub supported: bool,
    pub plan: Option<String>,
    pub account: Option<String>,
    pub windows: Vec<UsageWindow>,
    pub session: Option<String>,
    pub error: Option<String>,
}

/// Composer state the agent owns: what can be picked, what is picked, and live side panels.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatControls {
    pub models: Vec<ModelOption>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub modes: Vec<ModeOption>,
    pub mode: Option<String>,
    pub commands: Vec<CommandOption>,
    pub todos: Vec<TodoItem>,
    pub context: Option<ContextUsage>,
    pub usage: Option<PlanUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks: Option<Box<HookControls>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Box<McpControls>>,
    /// The session failed because the agent is signed out, and its adapter can sign it in.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sign_in: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpControls {
    pub servers: Vec<McpServer>,
    pub loading: bool,
    pub error: Option<String>,
    pub sign_in: Option<McpSignIn>,
    /// The agent reconnects every server at once instead of one by one.
    pub reconnects_all: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServer {
    pub name: String,
    pub status: McpServerStatus,
    pub error: Option<String>,
    pub source: Option<String>,
    pub tools: usize,
    pub toggleable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum McpServerStatus {
    Connected,
    Pending,
    NeedsAuth,
    Failed,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSignIn {
    pub server: String,
    pub url: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum McpAction {
    Reconnect,
    Enable,
    Disable,
    SignIn,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSetting {
    pub server: String,
    pub action: McpAction,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookControls {
    pub items: Vec<HookOption>,
    pub loading: bool,
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookOption {
    pub key: String,
    pub event_name: String,
    pub source_path: String,
    pub current_hash: String,
    pub enabled: bool,
    pub is_managed: bool,
    pub trust_status: String,
    pub matcher: Option<String>,
    pub handler_type: String,
    pub command: Option<String>,
    pub server: Option<String>,
    pub tool: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookSetting {
    pub key: String,
    pub hash: String,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub trust: bool,
}

impl ChatControls {
    pub fn efforts(&self) -> &[String] {
        self.model
            .as_deref()
            .and_then(|model| self.models.iter().find(|m| m.id == model))
            .map(|m| m.efforts.as_slice())
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChatImage {
    pub media_type: String,
    pub data: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ChatSetting {
    Model(String),
    Effort(String),
    Mode(String),
    Hooks,
    Hook(HookSetting),
    Mcp,
    McpServer(McpSetting),
    McpReconnectAll,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ReviewTarget {
    UncommittedChanges,
    BaseBranch { branch: String },
    Commit { sha: String, title: Option<String> },
    Custom { instructions: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DeltaField {
    Text,
    Detail,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ChatEvent {
    Items {
        items: Vec<ChatItem>,
    },
    Upsert {
        item: ChatItem,
    },
    Remove {
        id: String,
    },
    Delta {
        id: String,
        field: DeltaField,
        delta: String,
    },
    Pending {
        request: PendingRequest,
    },
    Resolved {
        id: String,
    },
    Status {
        status: ChatStatus,
    },
    Controls {
        controls: ChatControls,
    },
    /// Older items for a pane to place before the ones it holds; `earlier` more come before them.
    Earlier {
        items: Vec<ChatItem>,
        earlier: usize,
    },
    /// The agent retries a failed API request; `None` once it gets a response again.
    Retry {
        retry: Option<ApiRetry>,
    },
    /// The agent summarizes the conversation to free up context, until `false`.
    Compacting {
        compacting: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiRetry {
    pub attempt: Option<u64>,
    pub max_retries: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSnapshot {
    pub generation: u64,
    pub status: ChatStatus,
    pub items: Vec<ChatItem>,
    /// Items before `items` that a pane has not loaded yet.
    pub earlier: usize,
    pub pending: Vec<PendingRequest>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unanswered: Vec<UnansweredRequest>,
    #[serde(skip)]
    pub denied: Vec<PermissionDenial>,
    pub controls: ChatControls,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<ApiRetry>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    #[serde(skip)]
    pub background_agents: bool,
    /// Background work other than subagents still runs, which may wake the agent or never end.
    #[serde(skip)]
    pub background_work: bool,
    /// The last turn was stopped before it finished.
    #[serde(skip)]
    pub interrupted: bool,
    /// Why the agent's service refused the last turn, or the session itself.
    #[serde(skip)]
    pub blocked: Option<BlockKind>,
}

impl ChatSnapshot {
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            status: ChatStatus::Starting,
            items: Vec::new(),
            earlier: 0,
            pending: Vec::new(),
            unanswered: Vec::new(),
            denied: Vec::new(),
            controls: ChatControls::default(),
            retry: None,
            compacting: false,
            background_agents: false,
            background_work: false,
            interrupted: false,
            blocked: None,
        }
    }

    /// Only agent errors since the latest prompt count; tool failures stay in their own items.
    fn turn_error(&self) -> Option<&ChatItem> {
        self.items
            .iter()
            .rev()
            .filter(|item| item.origin.is_none())
            .find(|item| {
                matches!(
                    item.kind,
                    ItemKind::User | ItemKind::Error | ItemKind::Handoff
                )
            })
            .filter(|item| item.kind == ItemKind::Error)
    }

    pub fn has_error(&self) -> bool {
        self.turn_error().is_some()
    }

    pub fn error_message(&self) -> Option<&str> {
        self.turn_error().map(|item| item.text.as_str())
    }

    /// When the usage limit that ended the current turn renews, if one did.
    pub fn limit_resets_at(&self) -> Option<i64> {
        self.turn_error()?.limit_resets_at
    }

    /// Mirror of `applyChatEvent` in the webview; keep the two in step.
    pub fn apply(&mut self, event: &ChatEvent) {
        match event {
            ChatEvent::Items { items } => {
                self.items = items.clone();
                self.earlier = 0;
            }
            ChatEvent::Upsert { item } => match self.items.iter_mut().find(|i| i.id == item.id) {
                Some(existing) => *existing = item.clone(),
                None => self.items.push(item.clone()),
            },
            ChatEvent::Remove { id } => self.items.retain(|item| &item.id != id),
            ChatEvent::Delta { id, field, delta } => {
                if let Some(item) = self.items.iter_mut().find(|i| &i.id == id) {
                    match field {
                        DeltaField::Text => item.text.push_str(delta),
                        DeltaField::Detail => {
                            item.detail.get_or_insert_with(String::new).push_str(delta)
                        }
                    }
                }
            }
            ChatEvent::Pending { request } => {
                self.pending.retain(|p| p.id != request.id);
                self.pending.push(request.clone());
            }
            ChatEvent::Resolved { id } => self.pending.retain(|p| &p.id != id),
            ChatEvent::Status { status } => {
                if !status.is_live() {
                    self.pending.clear();
                }
                if !status.turn_in_progress() {
                    self.retry = None;
                    self.compacting = false;
                }
                self.status = status.clone();
            }
            ChatEvent::Controls { controls } => self.controls = controls.clone(),
            ChatEvent::Earlier { items, earlier } => {
                self.items.splice(0..0, items.iter().cloned());
                self.earlier = *earlier;
            }
            ChatEvent::Retry { retry } => self.retry = retry.clone(),
            ChatEvent::Compacting { compacting } => self.compacting = *compacting,
        }
    }

    pub fn item(&self, id: &str) -> Option<&ChatItem> {
        self.items.iter().find(|i| i.id == id)
    }
}

/// The user's answer to a pending request: a decision id for approvals, or answers keyed by
/// question id for questions.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatResponse {
    pub decision: Option<String>,
    pub message: Option<String>,
    pub plan: Option<String>,
    pub elicitation: Option<ElicitationResponse>,
    #[serde(default)]
    pub answers: HashMap<String, Vec<String>>,
}

/// What a provider wants done after handling input: events for the transcript, lines for the
/// agent's stdin, and a conversation id to remember for the next launch.
#[derive(Default)]
pub struct ProviderOutput {
    pub events: Vec<ChatEvent>,
    pub writes: Vec<String>,
    pub conversation: Option<String>,
    pub history_result: Option<Result<(), String>>,
    pub starts_turn: bool,
    pub completes_turn: bool,
    /// The turn it completes was stopped before it finished.
    pub interrupted: bool,
    /// The agent's service refused the turn it completes, or the session.
    pub blocked: Option<BlockKind>,
    /// Whether background subagents keep the session working after its turn ends.
    pub background_agents: Option<bool>,
    /// Whether background work other than subagents runs, which doesn't keep the turn going.
    pub background_work: Option<bool>,
    pub denials: Vec<PermissionDenial>,
    /// Items the agent's own history drops, which the app keeps with the conversation.
    pub kept: Vec<String>,
    /// The turn it starts is an idle compaction the app asked for.
    pub idle_compaction: bool,
    /// Sent user messages and the ids the agent's history replays them under.
    pub agent_ids: Vec<(String, String)>,
}

impl ProviderOutput {
    pub fn event(&mut self, event: ChatEvent) {
        self.events.push(event);
    }

    pub fn upsert(&mut self, item: ChatItem) {
        self.events.push(ChatEvent::Upsert { item });
    }

    pub fn keep(&mut self, item: ChatItem) {
        self.kept.push(item.id.clone());
        self.upsert(item);
    }

    pub fn status(&mut self, status: ChatStatus) {
        self.events.push(ChatEvent::Status { status });
    }

    pub fn controls(&mut self, controls: &ChatControls) {
        self.events.push(ChatEvent::Controls {
            controls: controls.clone(),
        });
    }

    pub fn write(&mut self, value: serde_json::Value) {
        self.writes.push(value.to_string());
    }
}

/// Why a session that had to resume a conversation failed.
pub fn resume_failure(reason: &str) -> String {
    format!("Could not resume that conversation ({reason})")
}

pub const INTERRUPTED_NOTICE: &str = "Interrupted";
/// A user message waiting for the turn in progress to end.
pub const QUEUED: &str = "queued";
/// A user message that redirected the turn in progress.
pub const STEERED: &str = "steered";
/// Leads a message that steered a turn; transcripts hide it since it starts with `<`.
pub const STEER_TAG: &str = "<steer>";
pub const STEER_CONTEXT: &str = "<steer>The user interrupted your previous turn to send the \
message below. A tool may have been cut off midway: check the current state of the work first, \
then resume it following the message.</steer>";

/// How the user ended the edit of a queued message; no `text` keeps it unchanged.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedEdit {
    pub text: Option<String>,
    #[serde(default)]
    pub steer: bool,
}

pub fn user_display_text(text: &str, image_count: usize) -> String {
    match image_count {
        0 => text.to_string(),
        count => {
            let label = if count == 1 {
                "[1 image]".to_string()
            } else {
                format!("[{count} images]")
            };
            if text.is_empty() {
                label
            } else {
                format!("{text}\n{label}")
            }
        }
    }
}

/// Translates one agent's stdio protocol. `send` may be called while a turn runs: providers
/// queue the message, marked `QUEUED`, rather than refusing it. The session owns the process and threading; the
/// provider only sees lines and user actions. `snapshot` is the state before this input.
pub trait ChatProvider: Send {
    fn set_headless(&mut self) {}
    fn shutdown(&mut self, _reason: &str, _out: &mut ProviderOutput) {}
    fn restore_selection(&mut self, _selection: super::preferences::ModelSelection) {}
    /// The model and effort the session must run with, given before `start` and over any restored
    /// ones. The session fails, rather than run with others, when the agent refuses them.
    fn require_selection(&mut self, selection: super::preferences::ModelSelection);
    fn fork(&mut self, _item_id: &str, _out: &mut ProviderOutput) -> Result<(), String> {
        Err("This agent cannot fork a running conversation".into())
    }
    /// The id the agent gave a message sent in this session, when it differs from the chat's.
    fn agent_message_id(&self, _item_id: &str) -> Option<String> {
        None
    }
    fn start(&mut self, out: &mut ProviderOutput);
    fn handle_line(&mut self, line: &str, snapshot: &ChatSnapshot, out: &mut ProviderOutput);
    fn send(
        &mut self,
        text: &str,
        images: &[ChatImage],
        out: &mut ProviderOutput,
    ) -> Result<(), String>;
    fn interrupt(&mut self, out: &mut ProviderOutput);
    /// Context the user gathered for their next message, such as a command they ran; the agent
    /// receives it ahead of that message.
    fn add_context(&mut self, context: String);
    /// Redirects the turn in progress with `text` at once, as the agent steers.
    fn steer(&mut self, text: &str, out: &mut ProviderOutput) -> Result<(), String> {
        self.send(text, &[], out)
    }
    /// Redirects the turn in progress with a message queued by `send`.
    fn steer_queued(&mut self, _item_id: &str, _out: &mut ProviderOutput) -> Result<(), String> {
        Err("This agent cannot steer a running turn".into())
    }
    /// Drops a message queued by `send` before it runs.
    fn unqueue(&mut self, _item_id: &str, _out: &mut ProviderOutput) -> Result<(), String> {
        Err("This agent does not queue messages".into())
    }
    /// Holds a message queued by `send` so it waits while the user edits it, and returns its text.
    fn hold_queued(&mut self, _item_id: &str, _out: &mut ProviderOutput) -> Result<String, String> {
        Err("This agent does not queue messages".into())
    }
    /// Ends the edit of a held message: `text` replaces it, and `steer` sends it into the turn in
    /// progress. It runs at once when no turn is in progress.
    fn release_queued(
        &mut self,
        _item_id: &str,
        _edit: &QueuedEdit,
        _out: &mut ProviderOutput,
    ) -> Result<(), String> {
        Err("This agent does not queue messages".into())
    }
    /// Changes a setting. An agent that answers later shows the new value once it takes it, or
    /// an error item when it refuses it.
    fn configure(&mut self, setting: &ChatSetting, out: &mut ProviderOutput) -> Result<(), String>;
    /// The agent has yet to answer a change of settings.
    fn configuring(&self) -> bool {
        false
    }
    fn compact(
        &mut self,
        instructions: Option<&str>,
        out: &mut ProviderOutput,
    ) -> Result<(), String>;
    /// Work that lives in the agent's process between turns and isn't shown as background work,
    /// so stopping the process would lose it.
    fn works_between_turns(&self, now: std::time::SystemTime) -> bool;
    /// How long the agent's prompt cache outlives the last turn; `None` skips idle compaction.
    fn prompt_cache_ttl(&self) -> Option<std::time::Duration> {
        None
    }
    fn refresh_usage(&mut self, out: &mut ProviderOutput) -> Result<(), String>;

    fn review(&mut self, _target: &ReviewTarget, _out: &mut ProviderOutput) -> Result<(), String> {
        Err("This agent has no native review; send /review as a message".into())
    }

    fn rename(&mut self, _title: &str, _out: &mut ProviderOutput) -> Result<(), String> {
        Err("This agent cannot rename a running conversation".into())
    }
    fn respond(
        &mut self,
        request_id: &str,
        response: &ChatResponse,
        snapshot: &ChatSnapshot,
        out: &mut ProviderOutput,
    ) -> Result<(), String>;
    /// The answer that resolves a request no one answered in time with `default`.
    fn unattended_response(&self, default: PendingDefault) -> ChatResponse;
    /// Signals that the agent raised something outside its stdio stream, such as an approval a
    /// subagent asks for; the session then calls `poll`. Taken once, when the session starts.
    fn side_channel(&mut self) -> Option<std::sync::mpsc::Receiver<()>> {
        None
    }
    fn poll(&mut self, _out: &mut ProviderOutput) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_errors_remain_until_the_next_prompt() {
        let mut snapshot = ChatSnapshot::new(1);
        snapshot
            .items
            .push(ChatItem::new("user-1", ItemKind::User, "Hello"));
        let mut tool = ChatItem::new("tool", ItemKind::Tool, "Command failed");
        tool.status = Some("failed".into());
        snapshot.items.push(tool);
        assert!(!snapshot.has_error());
        snapshot.items.push(ChatItem::new(
            "error",
            ItemKind::Error,
            "Insufficient credits",
        ));
        snapshot.status = ChatStatus::Idle;
        assert!(snapshot.has_error());
        snapshot
            .items
            .push(ChatItem::new("user-2", ItemKind::User, "Try again"));
        assert!(!snapshot.has_error());
        let mut carried = ChatItem::new("carried-error", ItemKind::Error, "Old error");
        carried.origin = Some("claude".into());
        snapshot.items.push(carried);
        assert!(!snapshot.has_error());
    }

    #[test]
    fn earlier_items_go_before_the_loaded_ones_until_items_are_replaced() {
        let mut snapshot = ChatSnapshot::new(1);
        snapshot.items = vec![ChatItem::new("b", ItemKind::User, "")];

        snapshot.apply(&ChatEvent::Earlier {
            items: vec![ChatItem::new("a", ItemKind::User, "")],
            earlier: 3,
        });
        let ids: Vec<_> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!((ids, snapshot.earlier), (vec!["a", "b"], 3));

        snapshot.apply(&ChatEvent::Items { items: Vec::new() });
        assert_eq!(snapshot.earlier, 0);
    }

    #[test]
    fn deltas_extend_known_items_and_ignore_unknown_ones() {
        let mut snapshot = ChatSnapshot::new(1);
        snapshot.apply(&ChatEvent::Upsert {
            item: ChatItem::new("a", ItemKind::Assistant, "Hel"),
        });
        snapshot.apply(&ChatEvent::Delta {
            id: "a".into(),
            field: DeltaField::Text,
            delta: "lo".into(),
        });
        snapshot.apply(&ChatEvent::Delta {
            id: "missing".into(),
            field: DeltaField::Text,
            delta: "x".into(),
        });
        snapshot.apply(&ChatEvent::Upsert {
            item: ChatItem::new("a", ItemKind::Assistant, "Hello!"),
        });
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.items[0].text, "Hello!");
        snapshot.apply(&ChatEvent::Remove { id: "a".into() });
        assert!(snapshot.items.is_empty());
    }

    #[test]
    fn pending_requests_clear_when_the_session_ends() {
        let mut snapshot = ChatSnapshot::new(1);
        let request = PendingRequest {
            id: "1".into(),
            title: "Run".into(),
            detail: None,
            format: DetailFormat::Text,
            kind: PendingKind::Unsupported,
        };
        snapshot.apply(&ChatEvent::Pending {
            request: request.clone(),
        });
        snapshot.apply(&ChatEvent::Pending { request });
        assert_eq!(snapshot.pending.len(), 1);
        snapshot.apply(&ChatEvent::Status {
            status: ChatStatus::Exited { code: Some(1) },
        });
        assert!(snapshot.pending.is_empty());
    }

    #[test]
    fn compacting_clears_once_no_turn_is_in_progress() {
        let mut snapshot = ChatSnapshot::new(1);
        snapshot.apply(&ChatEvent::Compacting { compacting: true });
        snapshot.apply(&ChatEvent::Status {
            status: ChatStatus::Busy,
        });
        assert!(snapshot.compacting);
        snapshot.apply(&ChatEvent::Status {
            status: ChatStatus::Idle,
        });
        assert!(!snapshot.compacting);
    }

    #[test]
    fn an_api_retry_clears_once_no_turn_is_in_progress() {
        let mut snapshot = ChatSnapshot::new(1);
        let retry = ApiRetry {
            attempt: Some(1),
            max_retries: Some(10),
            reason: None,
        };
        snapshot.apply(&ChatEvent::Retry { retry: Some(retry) });
        snapshot.apply(&ChatEvent::Status {
            status: ChatStatus::Busy,
        });
        assert!(snapshot.retry.is_some());
        snapshot.apply(&ChatEvent::Status {
            status: ChatStatus::Idle,
        });
        assert_eq!(snapshot.retry, None);
    }

    fn command(output: &str) -> ChatItem {
        ChatItem::new("c1", ItemKind::Command, "")
            .with_detail(Some(output.into()))
            .with_subagent_launch()
    }

    #[test]
    fn a_subagent_launch_is_read_from_the_cli_response() {
        let response = r#"{"data":{"agent":"codex","continued":false,"conversationId":"th1","name":"WOR-1","sessionId":"s1","subagent":true,"tab":"a1","taskId":"t2"},"ok":true}"#;
        let launch = command(&format!("Launch the subagent\n\n{response}\n"))
            .subagent_launch
            .unwrap();
        assert_eq!(
            launch,
            SubagentLaunch {
                task_id: "t2".into(),
                agent: "codex".into(),
                tab: "a1".into(),
                conversation_id: "th1".into(),
                name: Some("WOR-1".into()),
            }
        );
    }

    #[test]
    fn other_outputs_launch_no_subagent() {
        let owner = r#"{"data":{"agent":"claude","conversationId":"c1","tab":"a1","taskId":"t2"},"ok":true}"#;
        let failed = r#"{"error":{"code":"not_found"},"ok":false}"#;
        for output in [owner, failed, "{not json", "plain output"] {
            assert_eq!(command(output).subagent_launch, None, "{output}");
        }
        let unread = ChatItem::new("c1", ItemKind::Command, "").with_subagent_launch();
        assert_eq!(unread.subagent_launch, None);
    }
}
