//! Codex through the installed `codex app-server` (JSON-RPC over stdio). Verified against
//! codex-cli 0.163.0: initialize → account/read → thread/resume|start → turn/start (review/start from 0.159.1), with
//! command/file approvals, tool questions and MCP elicitations arriving as server requests.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{json, Value};

use super::codex_elicitation::{self, McpElicitation};
use super::codex_hooks;
use super::files;
use super::mcp;
use super::model::*;
use super::sent_images;
use super::shell;
use crate::agents::permission::PendingDefault;
use wtm_base::agent_session::BlockKind;

const UNSUPPORTED: i64 = -32601;
const REVIEW_UNSUPPORTED: &str = "This Codex version doesn't support /review; update codex-cli";
const ALWAYS_ALLOW_COMMAND: &str = "acceptWithExecpolicyAmendment";

fn base_commands() -> Vec<CommandOption> {
    vec![
        CommandOption::new("model", "Choose the model", CommandAction::Model),
        CommandOption::new(
            "effort",
            "Choose the reasoning effort",
            CommandAction::Effort,
        ),
        CommandOption::new(
            "plan",
            "Plan with Codex before it changes files",
            CommandAction::Mode {
                mode: "plan".into(),
            },
        ),
        CommandOption::new(
            "compact",
            "Summarize the conversation to free up context",
            CommandAction::Compact,
        ),
        CommandOption::new("review", "Review changes with Codex", CommandAction::Review),
        CommandOption::new("clear", "Start a new conversation", CommandAction::Clear),
        CommandOption::new(
            "status",
            "Show plan usage and limits",
            CommandAction::Status,
        ),
        CommandOption::new(
            "hooks",
            "Review and manage Codex hooks",
            CommandAction::Hooks,
        ),
        CommandOption::new("mcp", "Manage MCP servers", CommandAction::Mcp),
    ]
}

enum Call {
    Fork(usize),
    Inject,
    Initialize,
    Account,
    Resume,
    Start,
    Turn {
        context: Vec<Value>,
        /// Describes a message that waited in the queue, whose item is gone by now.
        queued: Option<String>,
    },
    Steer,
    Compact {
        mid_turn: bool,
    },
    Review,
    Models,
    Config,
    Skills,
    RateLimits,
    Hooks,
    HookWrite,
    McpConfig,
    McpStatus {
        config: Value,
        servers: Vec<Value>,
    },
    McpWrite,
    McpReload,
    McpSignIn,
    Ignore,
}

enum ServerRequest {
    Command {
        amendment: Option<Value>,
    },
    FileChange,
    /// Codex's history drops these, so the chat item showing them is kept by the app.
    Question {
        item: String,
        questions: Vec<Question>,
    },
    /// `request_user_input_async`: the question arrives as an agent message and is answered with
    /// a user message in the reply envelope, not a JSON-RPC response. Holds (id, title) per question.
    AsyncQuestion(Vec<(String, String)>),
    Elicitation(McpElicitation),
    Unsupported,
}

pub struct CodexProvider {
    turns: Vec<String>,
    user_turns: HashMap<String, String>,
    cwd: String,
    extra_dirs: Vec<String>,
    resume: Option<String>,
    next_id: u64,
    calls: HashMap<u64, Call>,
    requests: HashMap<String, (Value, ServerRequest)>,
    seen_elicitations: HashSet<String>,
    elicitation_ui: bool,
    thread_id: Option<String>,
    turn_id: Option<String>,
    busy: bool,
    retrying: bool,
    errors: u64,
    controls: ChatControls,
    selection_restored: bool,
    /// Unlike the model, the effort was given for this session, so the config does not replace it.
    effort_required: bool,
    /// The effort was restored with another model than the one the session must run with.
    effort_of_other_model: bool,
    skills: HashMap<String, String>,
    config_approval: Option<Value>,
    config_reviewer: Option<Value>,
    config_sandbox: Option<Value>,
    /// Approval policy every turn uses inside the workspace sandbox, whatever the composer mode.
    fixed_approval: Option<String>,
    /// Every turn runs in the read-only sandbox instead of the workspace one.
    read_only: bool,
    /// Items started and not completed yet.
    running_commands: HashSet<String>,
    /// Threads of subagents with a turn in progress.
    running_subagents: HashSet<String>,
    /// JSON schema every turn's final message follows.
    output_schema: Option<Value>,
    usage: PlanUsage,
    pinned: bool,
    /// Digest of the conversation this one continues, injected into every new thread.
    handoff: Option<String>,
    /// The commands the user ran, sent ahead of their next message.
    context: Vec<String>,
    /// Messages sent mid-turn, shown by a placeholder item until they run or steer the turn.
    queued: VecDeque<QueuedInput>,
    /// Steers Codex has yet to echo as user messages of the turn in progress.
    steered_echoes: usize,
    steered_items: HashSet<String>,
}

const STARTING_TURN: &str = "Codex is starting the turn; steer again in a moment";

struct QueuedInput {
    item: ChatItem,
    action: QueuedAction,
    text: String,
    image_paths: Vec<PathBuf>,
    /// Waits while the user edits it, even when its turn comes.
    held: bool,
}

enum QueuedAction {
    Message(Vec<Value>),
    /// Codex compacts by cutting the turn in progress, so a compaction asked mid-turn waits too.
    Compact,
}

impl CodexProvider {
    pub fn new(cwd: String, extra_dirs: Vec<String>, resume: Option<String>) -> Self {
        Self {
            turns: Vec::new(),
            user_turns: HashMap::new(),
            cwd,
            extra_dirs,
            resume,
            pinned: false,
            handoff: None,
            context: Vec::new(),
            next_id: 0,
            calls: HashMap::new(),
            requests: HashMap::new(),
            seen_elicitations: HashSet::new(),
            elicitation_ui: true,
            thread_id: None,
            turn_id: None,
            busy: false,
            retrying: false,
            errors: 0,
            controls: ChatControls {
                modes: vec![
                    ModeOption::new(
                        "auto",
                        "Approve for me",
                        "Codex reviews eligible approvals automatically; applies on the next turn",
                    ),
                    ModeOption::new(
                        "full",
                        "Full access",
                        "Codex runs without sandbox restrictions or approval prompts; applies on the next turn",
                    ),
                    ModeOption::new(
                        "default",
                        "Config default",
                        "Approvals follow your Codex config",
                    ),
                    ModeOption::new(
                        "ask",
                        "Ask for approval",
                        "Codex asks you before leaving the sandbox",
                    ),
                    ModeOption::new("plan", "Plan", "Codex plans with you before changing files"),
                ],
                mode: Some("auto".into()),
                commands: base_commands(),
                ..Default::default()
            },
            skills: HashMap::new(),
            selection_restored: false,
            effort_required: false,
            effort_of_other_model: false,
            queued: VecDeque::new(),
            steered_echoes: 0,
            steered_items: HashSet::new(),
            config_approval: None,
            config_reviewer: None,
            config_sandbox: None,
            fixed_approval: None,
            read_only: false,
            running_commands: HashSet::new(),
            running_subagents: HashSet::new(),
            output_schema: None,
            usage: PlanUsage::default(),
        }
    }

    /// Per-turn overrides: Codex applies model, effort and approval settings on each
    /// `turn/start`, so the composer's current choices are sent every time.
    fn turn_overrides(&self) -> serde_json::Map<String, Value> {
        let mut params = serde_json::Map::new();
        let controls = &self.controls;
        if let Some(model) = &controls.model {
            params.insert("model".into(), json!(model));
            let mode = if controls.mode.as_deref() == Some("plan") {
                "plan"
            } else {
                "default"
            };
            params.insert(
                "collaborationMode".into(),
                json!({ "mode": mode, "settings": { "model": model, "reasoning_effort": controls.effort, "developer_instructions": null } }),
            );
        }
        if let Some(effort) = &controls.effort {
            params.insert("effort".into(), json!(effort));
        }
        let workspace = if self.read_only {
            json!({ "type": "readOnly" })
        } else {
            json!({ "type": "workspaceWrite", "writableRoots": self.extra_dirs })
        };
        let (approval, reviewer, sandbox) = match controls.mode.as_deref() {
            _ if self.fixed_approval.is_some() => {
                (json!(self.fixed_approval), json!("user"), workspace)
            }
            Some("ask") => (json!("on-request"), json!("user"), workspace),
            Some("full") => (
                json!("never"),
                json!("user"),
                json!({ "type": "dangerFullAccess" }),
            ),
            Some("default") => (
                self.config_approval.clone().unwrap_or(json!("on-request")),
                self.config_reviewer.clone().unwrap_or(json!("user")),
                self.config_sandbox.clone().unwrap_or(workspace),
            ),
            _ => (json!("on-request"), json!("auto_review"), workspace),
        };
        params.insert("approvalPolicy".into(), approval);
        params.insert("approvalsReviewer".into(), reviewer);
        params.insert("sandboxPolicy".into(), sandbox);
        if let Some(schema) = &self.output_schema {
            params.insert("outputSchema".into(), schema.clone());
        }
        params
    }

    fn take_context(&mut self) -> Vec<Value> {
        self.context
            .drain(..)
            .map(|context| json!({ "type": "text", "text": context, "text_elements": [] }))
            .collect()
    }

    /// Keeps the context of a message that never reached Codex for the next one.
    fn restore_context(&mut self, parts: Vec<Value>) {
        let texts = parts.iter().filter_map(|part| part["text"].as_str());
        let restored: Vec<String> = texts.map(String::from).collect();
        self.context.splice(0..0, restored);
    }

    fn user_input(&self, text: &str, image_paths: &[PathBuf]) -> Vec<Value> {
        let mut input: Vec<Value> = image_paths
            .iter()
            .map(|path| json!({ "type": "localImage", "path": path }))
            .collect();
        if !text.is_empty() || input.is_empty() {
            input.push(json!({ "type": "text", "text": text, "text_elements": [] }));
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        for path in files::mentioned_paths(text) {
            let absolute = files::resolve_mention(&path, Path::new(&self.cwd), home.as_deref());
            let name = path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(&path);
            input.push(json!({ "type": "mention", "name": name, "path": absolute }));
        }
        for token in text.split_whitespace() {
            if let Some((name, path)) = token
                .strip_prefix('$')
                .and_then(|name| self.skills.get_key_value(name))
            {
                input.push(json!({ "type": "skill", "name": name, "path": path }));
            }
        }
        input
    }

    fn adopt_models(&mut self, result: &Value) {
        self.controls.models = result["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|model| model["hidden"] != true)
            .filter_map(|model| {
                Some(ModelOption {
                    id: model["id"].as_str()?.to_string(),
                    label: model["displayName"]
                        .as_str()
                        .or(model["id"].as_str())?
                        .to_string(),
                    description: model["description"].as_str().map(String::from),
                    efforts: model["supportedReasoningEfforts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|effort| effort["reasoningEffort"].as_str().map(String::from))
                        .collect(),
                    images: accepts_images(model),
                })
            })
            .collect();
        if self.controls.model.is_none() {
            self.controls.model = result["data"]
                .as_array()
                .and_then(|models| models.iter().find(|m| m["isDefault"] == true))
                .and_then(|m| m["id"].as_str())
                .map(String::from);
        }
        self.keep_selected_model_listed();
        if std::mem::take(&mut self.effort_of_other_model) {
            self.drop_unsupported_effort();
        }
    }

    fn drop_unsupported_effort(&mut self) {
        let efforts = self.controls.efforts();
        if let Some(effort) = &self.controls.effort {
            if !efforts.is_empty() && !efforts.contains(effort) {
                self.controls.effort = None;
            }
        }
    }

    fn keep_selected_model_listed(&mut self) {
        if let Some(model) = &self.controls.model {
            if !self.controls.models.is_empty()
                && !self.controls.models.iter().any(|m| &m.id == model)
            {
                self.controls.models.push(ModelOption {
                    id: model.clone(),
                    label: model.clone(),
                    description: Some("From your Codex config".into()),
                    efforts: Vec::new(),
                    images: true,
                });
            }
        }
    }

    fn adopt_config(&mut self, result: &Value) {
        let config = &result["config"];
        if !self.selection_restored {
            if let Some(model) = config["model"].as_str() {
                self.controls.model = Some(model.to_string());
            }
            let effort = config["model_reasoning_effort"].as_str();
            if let Some(effort) = effort.filter(|_| !self.effort_required) {
                self.controls.effort = Some(effort.to_string());
            }
        }
        self.config_approval = Some(config["approval_policy"].clone()).filter(|v| !v.is_null());
        self.config_reviewer = Some(config["approvals_reviewer"].clone()).filter(|v| !v.is_null());
        self.keep_selected_model_listed();
    }

    fn adopt_skills(&mut self, result: &Value) {
        self.skills.clear();
        let mut commands = base_commands();
        for skill in result["data"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|entry| entry["skills"].as_array().into_iter().flatten())
            .filter(|skill| skill["enabled"] != false)
        {
            let (Some(name), Some(path)) = (skill["name"].as_str(), skill["path"].as_str()) else {
                continue;
            };
            if self
                .skills
                .insert(name.to_string(), path.to_string())
                .is_some()
            {
                continue;
            }
            let description = skill["shortDescription"]
                .as_str()
                .or(skill["description"].as_str())
                .unwrap_or_default();
            commands.push(CommandOption::new(
                name,
                description,
                CommandAction::Insert {
                    text: format!("${name} "),
                },
            ));
        }
        self.controls.commands = commands;
    }

    fn call(&mut self, out: &mut ProviderOutput, call: Call, method: &str, params: Value) {
        self.next_id += 1;
        self.calls.insert(self.next_id, call);
        out.write(json!({ "id": self.next_id, "method": method, "params": params }));
    }

    fn thread_params(&self) -> Value {
        json!({
            "cwd": self.cwd,
            "config": { "sandbox_workspace_write": { "writable_roots": self.extra_dirs } },
        })
    }

    fn refresh_hooks(&mut self, out: &mut ProviderOutput) {
        let hooks = self.controls.hooks.get_or_insert_with(Default::default);
        hooks.loading = true;
        hooks.error = None;
        out.controls(&self.controls);
        self.call(
            out,
            Call::Hooks,
            "hooks/list",
            json!({ "cwds": [self.cwd] }),
        );
    }

    /// A conversation picked by the user or with messages must resume or fail; never replace it
    /// with a new thread.
    pub fn pinned(mut self) -> Self {
        self.pinned = true;
        self
    }

    pub fn continuing(mut self, handoff: Option<String>) -> Self {
        self.handoff = handoff;
        self
    }

    pub fn fixed_approval(mut self, approval: &str) -> Self {
        self.fixed_approval = Some(approval.to_string());
        self
    }

    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    pub fn output_schema(mut self, schema: Value) -> Self {
        self.output_schema = Some(schema);
        self
    }

    /// Seeds a new thread with the earlier conversation as model-visible history. The chat stays
    /// starting until Codex has it, so the first message cannot overtake it.
    fn inject_handoff(&mut self, out: &mut ProviderOutput) -> bool {
        let (Some(handoff), Some(thread_id)) = (&self.handoff, &self.thread_id) else {
            return false;
        };
        let params = json!({
            "threadId": thread_id,
            "items": [{
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": handoff }],
            }],
        });
        self.call(out, Call::Inject, "thread/inject_items", params);
        out.status(ChatStatus::Starting);
        true
    }

    fn start_thread(&mut self, out: &mut ProviderOutput) {
        match self.resume.take() {
            Some(thread_id) => {
                let mut params = self.thread_params();
                params["threadId"] = json!(thread_id);
                self.call(out, Call::Resume, "thread/resume", params);
            }
            None => {
                let params = self.thread_params();
                self.call(out, Call::Start, "thread/start", params);
            }
        }
    }

    fn error_item(&mut self, message: impl Into<String>) -> ChatItem {
        self.errors += 1;
        ChatItem::new(format!("error-{}", self.errors), ItemKind::Error, message)
    }

    fn reject_turn(&mut self, error: impl Into<String>, out: &mut ProviderOutput) {
        out.completes_turn = true;
        let item = self.error_item(error);
        out.upsert(item);
        self.turn_id = None;
        self.busy = false;
        out.status(ChatStatus::Idle);
        self.run_next_queued(out);
    }

    fn start_turn(&mut self, input: Vec<Value>, queued: Option<String>, out: &mut ProviderOutput) {
        let mut params = self.turn_overrides();
        params.insert("threadId".into(), json!(self.thread_id));
        params.insert("input".into(), json!(&input));
        params.insert("summary".into(), json!("auto"));
        self.call(
            out,
            Call::Turn {
                context: input_context(&input),
                queued,
            },
            "turn/start",
            Value::Object(params),
        );
        out.starts_turn = true;
        self.busy = true;
        out.status(ChatStatus::Busy);
    }

    fn ensure_thread(&self) -> Result<(), String> {
        self.thread_id
            .as_ref()
            .ok_or("Codex conversation is not ready yet")?;
        Ok(())
    }

    /// Compaction runs as a turn of its own; until it starts, nothing else may start one.
    fn start_compaction(&mut self, out: &mut ProviderOutput) {
        self.call(
            out,
            Call::Compact {
                mid_turn: self.busy,
            },
            "thread/compact/start",
            json!({ "threadId": self.thread_id }),
        );
        self.busy = true;
        out.status(ChatStatus::Busy);
    }

    fn steer_input(&mut self, input: Vec<Value>, out: &mut ProviderOutput) -> Result<(), String> {
        let (Some(thread_id), Some(turn_id)) = (self.thread_id.clone(), self.turn_id.clone())
        else {
            return Err(STARTING_TURN.into());
        };
        self.call(
            out,
            Call::Steer,
            "turn/steer",
            json!({ "threadId": thread_id, "input": input, "expectedTurnId": turn_id }),
        );
        self.steered_echoes += 1;
        Ok(())
    }

    fn run_next_queued(&mut self, out: &mut ProviderOutput) {
        let Some(next) = self
            .queued
            .iter()
            .position(|queued| !queued.held)
            .and_then(|index| self.queued.remove(index))
        else {
            return;
        };
        out.event(ChatEvent::Remove { id: next.item.id });
        match next.action {
            QueuedAction::Message(input) => {
                let message = message_with_image_count(&next.text, next.image_paths.len());
                self.start_turn(input, Some(message), out)
            }
            QueuedAction::Compact => self.start_compaction(out),
        }
    }

    fn queued_index(&self, item_id: &str) -> Result<usize, String> {
        self.queued
            .iter()
            .position(|queued| queued.item.id == item_id)
            .ok_or_else(|| "That message is no longer queued".into())
    }

    /// Codex echoes a steer as a user message of the turn in progress, under its own id.
    fn mark_steered(&mut self, item: &mut ChatItem, started: bool) {
        if started && self.steered_echoes > 0 {
            self.steered_echoes -= 1;
            self.steered_items.insert(item.id.clone());
        }
        if self.steered_items.contains(&item.id) {
            item.status = Some(STEERED.into());
        }
    }

    fn adopt_thread(&mut self, thread: &Value, out: &mut ProviderOutput) {
        let Some(id) = thread["id"].as_str() else {
            return;
        };
        self.thread_id = Some(id.to_string());
        self.turns.clear();
        self.user_turns.clear();
        for turn in thread["turns"].as_array().into_iter().flatten() {
            if let Some(id) = turn["id"].as_str() {
                self.turns.push(id.to_string());
                for item in turn["items"].as_array().into_iter().flatten() {
                    if item["type"] == "userMessage" {
                        if let Some(item_id) = item["id"].as_str() {
                            self.user_turns.insert(item_id.to_string(), id.to_string());
                        }
                    }
                }
            }
        }
        out.conversation = Some(id.to_string());
        let cwd = self.cwd.clone();
        self.call(out, Call::Skills, "skills/list", json!({ "cwds": [cwd] }));
        out.event(ChatEvent::Items {
            items: thread_items(thread),
        });
        let active = thread["status"]["type"] == "active";
        self.busy = active;
        if active {
            self.turn_id = thread["turns"]
                .as_array()
                .and_then(|turns| turns.last())
                .and_then(|turn| turn["id"].as_str())
                .map(String::from);
        }
        out.status(if active {
            ChatStatus::Busy
        } else {
            ChatStatus::Idle
        });
    }

    fn handle_response(&mut self, id: u64, message: &Value, out: &mut ProviderOutput) {
        let Some(call) = self.calls.remove(&id) else {
            return;
        };
        let review_unsupported =
            matches!(call, Call::Review) && message["error"]["code"].as_i64() == Some(UNSUPPORTED);
        let error = if review_unsupported {
            Some(REVIEW_UNSUPPORTED)
        } else {
            message["error"]["message"].as_str()
        };
        let result = &message["result"];
        match call {
            Call::Hooks | Call::HookWrite => {
                let error = if message["error"]["code"] == UNSUPPORTED {
                    Some("This Codex version does not support /hooks; update codex-cli".into())
                } else {
                    error.map(str::to_owned)
                };
                if let Some(error) = error {
                    let hooks = self.controls.hooks.get_or_insert_with(Default::default);
                    hooks.loading = false;
                    hooks.error = Some(error);
                } else if matches!(call, Call::HookWrite) {
                    self.refresh_hooks(out);
                    return;
                } else {
                    match codex_hooks::parse(result, &self.cwd) {
                        Ok(hooks) => self.controls.hooks = Some(Box::new(hooks)),
                        Err(error) => {
                            let hooks = self.controls.hooks.get_or_insert_with(Default::default);
                            hooks.loading = false;
                            hooks.error = Some(error);
                        }
                    }
                }
                out.controls(&self.controls);
            }
            Call::Fork(expected) => {
                let result = match error {
                    Some(error) => Err(format!("Could not fork the conversation: {error}")),
                    None if result["thread"]["turns"].as_array().map(Vec::len)
                        != Some(expected)
                        || result["thread"]["id"].as_str().is_none()
                        || result["thread"]["id"].as_str() == self.thread_id.as_deref() =>
                    {
                        Err(
                            "This Codex version cannot fork at this message; update codex-cli"
                                .into(),
                        )
                    }
                    None => {
                        self.adopt_thread(&result["thread"], out);
                        self.controls.todos.clear();
                        self.controls.context = None;
                        out.controls(&self.controls);
                        Ok(())
                    }
                };
                self.busy = false;
                out.status(ChatStatus::Idle);
                if result.is_ok() && expected == 0 {
                    self.inject_handoff(out);
                }
                out.history_result = Some(result);
            }
            Call::Initialize => match error {
                Some(error) => fail(out, format!("Codex did not start: {error}")),
                None => {
                    out.write(json!({ "method": "initialized" }));
                    self.call(out, Call::Account, "account/read", json!({}));
                }
            },
            Call::Account => {
                if result["account"].is_null() && result["requiresOpenaiAuth"] == true {
                    out.blocked = Some(BlockKind::SignedOut);
                    fail(
                        out,
                        "Codex is not signed in. Run `codex login` in a terminal, then restart the chat."
                            .into(),
                    );
                } else {
                    let account = &result["account"];
                    self.usage.plan = account["planType"].as_str().map(String::from);
                    self.usage.account = account["email"].as_str().map(String::from);
                    self.call(out, Call::Models, "model/list", json!({}));
                    self.call(
                        out,
                        Call::Config,
                        "config/read",
                        json!({ "includeLayers": false }),
                    );
                    self.start_thread(out);
                }
            }
            Call::Models if error.is_none() => {
                self.adopt_models(result);
                out.controls(&self.controls);
            }
            Call::Config if error.is_none() => {
                self.adopt_config(result);
                out.controls(&self.controls);
            }
            Call::Skills if error.is_none() => {
                self.adopt_skills(result);
                out.controls(&self.controls);
            }
            Call::Resume => match error {
                Some(error) if self.pinned => {
                    fail(out, resume_failure(error));
                }
                Some(_) => self.start_thread(out),
                None => {
                    self.config_sandbox = Some(result["sandbox"].clone()).filter(|v| !v.is_null());
                    self.adopt_thread(&result["thread"], out);
                }
            },
            Call::Start => match error {
                Some(error) => fail(
                    out,
                    format!("Could not start a Codex conversation: {error}"),
                ),
                None => {
                    self.config_sandbox = Some(result["sandbox"].clone()).filter(|v| !v.is_null());
                    self.adopt_thread(&result["thread"], out);
                    self.inject_handoff(out);
                }
            },
            Call::Inject => {
                if let Some(error) = error {
                    let item = self.error_item(format!(
                        "Codex did not receive the earlier conversation ({error}); it starts without that context."
                    ));
                    out.upsert(item);
                }
                out.status(ChatStatus::Idle);
            }
            Call::Steer => {
                if let Some(error) = error {
                    self.steered_echoes = self.steered_echoes.saturating_sub(1);
                    let item = self.error_item(format!("Codex did not take the message: {error}"));
                    out.upsert(item);
                }
            }
            Call::Compact { mid_turn } => {
                if let Some(error) = error {
                    let error = format!("Codex did not compact the conversation: {error}");
                    if mid_turn {
                        let item = self.error_item(error);
                        out.upsert(item);
                    } else {
                        self.reject_turn(error, out);
                    }
                }
            }
            Call::Turn { context, queued } if error.is_some() => {
                self.restore_context(context);
                let mut error = error.unwrap_or_default().to_string();
                if let Some(message) = queued {
                    error.push_str(&format!("\n\nMessage not sent: {message}"));
                }
                self.reject_turn(error, out);
            }
            Call::Turn { .. } | Call::Review => match error {
                Some(error) => self.reject_turn(error, out),
                None => {
                    if let Some(turn) = result["turn"]["id"].as_str() {
                        self.turn_id = Some(turn.to_string());
                    }
                }
            },
            Call::RateLimits => {
                match error {
                    None => {
                        self.usage.supported = true;
                        self.usage.error = None;
                        self.adopt_rate_limits(&result["rateLimits"]);
                    }
                    Some(_) if message["error"]["code"] == UNSUPPORTED => {
                        self.usage.supported = false;
                        self.usage.error = None;
                    }
                    Some(error) => self.usage.error = Some(error.to_string()),
                }
                self.publish_usage(out);
            }
            Call::McpConfig
            | Call::McpStatus { .. }
            | Call::McpWrite
            | Call::McpReload
            | Call::McpSignIn => self.handle_mcp_response(call, message, out),
            Call::Models | Call::Config | Call::Skills | Call::Ignore => {}
        }
    }

    fn handle_mcp_response(&mut self, call: Call, message: &Value, out: &mut ProviderOutput) {
        if let Some(error) = message["error"]["message"].as_str() {
            let error = if message["error"]["code"] == UNSUPPORTED {
                "This Codex version does not support /mcp; update codex-cli"
            } else {
                error
            };
            mcp::failed(&mut self.controls.mcp, error.to_string());
            out.controls(&self.controls);
            return;
        }
        let result = &message["result"];
        match call {
            Call::McpConfig => self.list_mcp_servers(result.clone(), Vec::new(), None, out),
            Call::McpStatus {
                config,
                mut servers,
            } => {
                servers.extend(result["data"].as_array().into_iter().flatten().cloned());
                if let Some(cursor) = result["nextCursor"].as_str() {
                    self.list_mcp_servers(config, servers, Some(cursor), out);
                    return;
                }
                mcp::listed(
                    &mut self.controls.mcp,
                    mcp::codex_servers(&servers, &config),
                );
                out.controls(&self.controls);
            }
            Call::McpWrite => self.reload_mcp_servers(out),
            Call::McpReload => self.refresh_mcp(out),
            _ => match result["authorizationUrl"].as_str() {
                Some(url) => {
                    let mcp = self.controls.mcp.get_or_insert_with(Default::default);
                    mcp.loading = false;
                    if let Some(sign_in) = &mut mcp.sign_in {
                        sign_in.url = url.to_string();
                    }
                    out.controls(&self.controls);
                }
                None => self.refresh_mcp(out),
            },
        }
    }

    fn refresh_mcp(&mut self, out: &mut ProviderOutput) {
        mcp::loading(&mut self.controls.mcp, true);
        out.controls(&self.controls);
        let params = json!({ "cwd": self.cwd, "includeLayers": true });
        self.call(out, Call::McpConfig, "config/read", params);
    }

    fn list_mcp_servers(
        &mut self,
        config: Value,
        servers: Vec<Value>,
        cursor: Option<&str>,
        out: &mut ProviderOutput,
    ) {
        let params = json!({
            "threadId": self.thread_id,
            "detail": "toolsAndAuthOnly",
            "cursor": cursor,
        });
        let call = Call::McpStatus { config, servers };
        self.call(out, call, "mcpServerStatus/list", params);
    }

    fn reload_mcp_servers(&mut self, out: &mut ProviderOutput) {
        mcp::loading(&mut self.controls.mcp, true);
        out.controls(&self.controls);
        self.call(out, Call::McpReload, "config/mcpServer/reload", Value::Null);
    }

    fn change_mcp_server(&mut self, setting: &McpSetting, out: &mut ProviderOutput) {
        let mcp = mcp::loading(&mut self.controls.mcp, true);
        mcp.sign_in = None;
        match setting.action {
            McpAction::Reconnect => {
                out.controls(&self.controls);
                self.call(out, Call::McpReload, "config/mcpServer/reload", Value::Null);
            }
            McpAction::Enable | McpAction::Disable => {
                out.controls(&self.controls);
                let enabled = setting.action == McpAction::Enable;
                let params = mcp::codex_toggle_params(&setting.server, enabled);
                self.call(out, Call::McpWrite, "config/batchWrite", params);
            }
            McpAction::SignIn => {
                mcp.sign_in = Some(McpSignIn {
                    server: setting.server.clone(),
                    url: String::new(),
                });
                out.controls(&self.controls);
                let params = json!({ "name": setting.server, "threadId": self.thread_id });
                self.call(out, Call::McpSignIn, "mcpServer/oauth/login", params);
            }
        }
    }

    fn handle_mcp_notification(&mut self, method: &str, params: &Value, out: &mut ProviderOutput) {
        let Some(mcp) = self.controls.mcp.as_mut() else {
            return;
        };
        if method == "mcpServer/startupStatus/updated" {
            if mcp::codex_startup_status(mcp, params) {
                out.controls(&self.controls);
            }
            return;
        }
        if mcp.sign_in.as_ref().map(|sign_in| sign_in.server.as_str()) != params["name"].as_str() {
            return;
        }
        mcp.sign_in = None;
        if params["success"] == true {
            self.reload_mcp_servers(out);
        } else {
            let error = params["error"].as_str().unwrap_or("Sign-in did not finish");
            mcp::failed(&mut self.controls.mcp, error.to_string());
            out.controls(&self.controls);
        }
    }

    fn adopt_rate_limits(&mut self, snapshot: &Value) {
        if let Some(plan) = snapshot["planType"].as_str() {
            self.usage.plan = Some(plan.to_string());
        }
        for id in ["primary", "secondary"] {
            let window = &snapshot[id];
            if window.is_null() {
                continue;
            }
            self.usage.windows.retain(|w| w.id != id);
            if let Some(window) = usage_window(id, window) {
                self.usage.windows.push(window);
            }
        }
        self.usage.windows.sort_by(|a, b| a.id.cmp(&b.id));
    }

    /// When the usage limit behind `error` renews: the time the error names, or else the latest
    /// reset among the windows used up.
    fn limit_resets_at(&self, error: &Value) -> Option<i64> {
        let info = &error["codexErrorInfo"];
        if info != "usageLimitExceeded" && info.get("usageLimitExceeded").is_none() {
            return None;
        }
        info["usageLimitExceeded"]["resetsAt"].as_i64().or_else(|| {
            self.usage
                .windows
                .iter()
                .filter(|window| window.used_percent >= 100.0)
                .filter_map(|window| window.resets_at)
                .max()
        })
    }

    fn publish_usage(&mut self, out: &mut ProviderOutput) {
        self.controls.usage = Some(self.usage.clone());
        out.controls(&self.controls);
    }

    /// A command sent to the background completes after its turn does.
    fn track_command(&mut self, item: &Value, started: bool) {
        let Some(id) = item["id"].as_str() else {
            return;
        };
        if started {
            if item["type"] == "commandExecution" {
                self.running_commands.insert(id.to_string());
            }
        } else {
            self.running_commands.remove(id);
        }
    }

    fn track_subagent(&mut self, thread: &str, method: &str) {
        match method {
            "turn/started" => {
                self.running_subagents.insert(thread.to_string());
            }
            "turn/completed" => {
                self.running_subagents.remove(thread);
            }
            _ => {}
        }
    }

    fn handle_notification(
        &mut self,
        method: &str,
        params: &Value,
        snapshot: &ChatSnapshot,
        out: &mut ProviderOutput,
    ) {
        let other_thread = params["threadId"]
            .as_str()
            .filter(|id| Some(*id) != self.thread_id.as_deref());
        if let Some(thread) = other_thread {
            self.track_subagent(thread, method);
            return;
        }
        self.end_retry_on_response(method, out);
        if matches!(
            method,
            "mcpServer/startupStatus/updated" | "mcpServer/oauthLogin/completed"
        ) {
            self.handle_mcp_notification(method, params, out);
            return;
        }
        match method {
            "turn/started" => {
                self.turn_id = params["turn"]["id"].as_str().map(String::from);
                if let Some(id) = &self.turn_id {
                    if !self.turns.contains(id) {
                        self.turns.push(id.clone());
                    }
                }
                self.busy = true;
                out.status(ChatStatus::Busy);
            }
            "turn/completed" => {
                out.completes_turn = true;
                out.interrupted = params["turn"]["status"] == "interrupted";
                self.turn_id = None;
                self.busy = false;
                self.retrying = false;
                let error = &params["turn"]["error"];
                out.blocked = refusal(error);
                if let Some(message) = error["message"].as_str() {
                    let item = self
                        .error_item(message)
                        .with_limit_resets_at(self.limit_resets_at(error));
                    out.upsert(item);
                }
                if let Some(marker) = interrupted_marker(&params["turn"]) {
                    out.upsert(marker);
                }
                let duration_ms = params["turn"]["durationMs"].as_u64();
                if let Some(summary) = ChatItem::turn_summary(duration_ms, None) {
                    out.upsert(summary);
                }
                out.status(ChatStatus::Idle);
                self.steered_echoes = 0;
                self.run_next_queued(out);
            }
            "item/started" | "item/completed" => {
                self.track_command(&params["item"], method == "item/started");
                if let Some(mut item) = map_item(&params["item"]) {
                    if item.kind == ItemKind::Reasoning {
                        item.status = Some(
                            if method == "item/started" {
                                "inProgress"
                            } else {
                                "completed"
                            }
                            .into(),
                        );
                    }
                    if item.kind == ItemKind::User {
                        if let Some(turn) = params["turnId"].as_str().or(self.turn_id.as_deref()) {
                            self.user_turns.insert(item.id.clone(), turn.to_string());
                        }
                        self.mark_steered(&mut item, method == "item/started");
                    }
                    out.upsert(item);
                }
                if method == "item/completed" {
                    self.register_async_questions(&params["item"], out);
                }
            }
            "item/agentMessage/delta" => {
                delta(params, ItemKind::Assistant, DeltaField::Text, snapshot, out)
            }
            "item/reasoning/summaryTextDelta" => {
                delta(params, ItemKind::Reasoning, DeltaField::Text, snapshot, out)
            }
            "item/commandExecution/outputDelta" => {
                delta(params, ItemKind::Command, DeltaField::Detail, snapshot, out)
            }
            "turn/plan/updated" => {
                self.controls.todos = params["plan"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|step| TodoItem {
                        text: step["step"].as_str().unwrap_or_default().to_string(),
                        status: step["status"].as_str().unwrap_or("pending").to_string(),
                    })
                    .collect();
                out.controls(&self.controls);
            }
            "thread/tokenUsage/updated" => {
                let usage = &params["tokenUsage"];
                if let (Some(used), Some(max)) = (
                    usage["last"]["totalTokens"].as_u64(),
                    usage["modelContextWindow"].as_u64(),
                ) {
                    self.controls.context = Some(ContextUsage { used, max });
                    out.controls(&self.controls);
                }
            }
            "account/rateLimits/updated" => {
                self.usage.supported = true;
                self.adopt_rate_limits(&params["rateLimits"]);
                self.publish_usage(out);
            }
            "serverRequest/resolved" => {
                let elicitation_id = codex_elicitation::request_key(&params["requestId"]);
                let id = if self.requests.contains_key(&elicitation_id) {
                    elicitation_id
                } else {
                    request_key(&params["requestId"])
                };
                if let Some((_, kind)) = self.requests.remove(&id) {
                    match kind {
                        ServerRequest::Question { item, .. } => {
                            finish_question(snapshot, &item, None, out)
                        }
                        ServerRequest::Elicitation(elicitation) => {
                            elicitation.log_resolution(&id, "resolved externally")
                        }
                        _ => {}
                    }
                    out.event(ChatEvent::Resolved { id });
                }
            }
            "error" if params["willRetry"] == true => {
                self.retrying = true;
                out.event(ChatEvent::Retry {
                    retry: Some(api_retry(&params["error"])),
                });
            }
            "error" => {
                let message = params["error"]["message"]
                    .as_str()
                    .unwrap_or("Codex reported an error")
                    .to_string();
                let item = self
                    .error_item(message)
                    .with_limit_resets_at(self.limit_resets_at(&params["error"]));
                out.upsert(item);
            }
            _ => {}
        }
    }

    fn end_retry_on_response(&mut self, method: &str, out: &mut ProviderOutput) {
        if self.retrying && method.starts_with("item/") {
            self.retrying = false;
            out.event(ChatEvent::Retry { retry: None });
        }
    }

    fn handle_request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
        snapshot: &ChatSnapshot,
        out: &mut ProviderOutput,
    ) {
        if method == "mcpServer/elicitation/request" {
            self.handle_elicitation(id, params, out);
            return;
        }
        let key = request_key(id);
        let (kind, request) = match method {
            "item/commandExecution/requestApproval" => {
                let amendment = Some(params["proposedExecpolicyAmendment"].clone())
                    .filter(|amendment| !amendment.is_null());
                let mut decisions = approval_decisions();
                if let (Some(amendment), PendingKind::Approval { decisions, .. }) =
                    (&amendment, &mut decisions)
                {
                    let prefix = amendment
                        .as_array()
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    decisions.insert(
                        2,
                        Decision::new(ALWAYS_ALLOW_COMMAND, &format!("Always allow `{prefix}`")),
                    );
                }
                (
                    ServerRequest::Command { amendment },
                    PendingRequest {
                        id: key.clone(),
                        title: "Run command".into(),
                        detail: join_detail([
                            params["command"].as_str().map(|c| format!("$ {c}")),
                            params["cwd"].as_str().map(|cwd| format!("in {cwd}")),
                            params["reason"].as_str().map(String::from),
                        ]),
                        format: DetailFormat::Text,
                        kind: decisions,
                    },
                )
            }
            "item/fileChange/requestApproval" => {
                let changes = params["itemId"]
                    .as_str()
                    .and_then(|item| snapshot.item(item))
                    .and_then(|item| item.detail.clone());
                (
                    ServerRequest::FileChange,
                    PendingRequest {
                        id: key.clone(),
                        title: "Apply file changes".into(),
                        detail: join_detail([
                            params["reason"].as_str().map(String::from),
                            params["grantRoot"]
                                .as_str()
                                .map(|root| format!("Grants write access to {root}")),
                            changes,
                        ]),
                        format: DetailFormat::Diff,
                        kind: approval_decisions(),
                    },
                )
            }
            "item/tool/requestUserInput" => {
                let questions: Vec<Question> = params["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(map_question)
                    .collect();
                let item = params["itemId"].as_str().map_or_else(
                    || format!("question-{}", uuid::Uuid::new_v4()),
                    String::from,
                );
                out.keep(question_item(&item, &questions));
                (
                    ServerRequest::Question {
                        item,
                        questions: questions.clone(),
                    },
                    PendingRequest {
                        id: key.clone(),
                        title: "Codex has a question".into(),
                        detail: None,
                        format: DetailFormat::Text,
                        kind: PendingKind::Question { questions },
                    },
                )
            }
            other => (
                ServerRequest::Unsupported,
                PendingRequest {
                    id: key.clone(),
                    title: format!("Codex request not supported in chat: {other}"),
                    detail: Some(
                        "Reject it here, or answer it from the Codex terminal instead.".into(),
                    ),
                    format: DetailFormat::Text,
                    kind: PendingKind::Unsupported,
                },
            ),
        };
        self.requests.insert(key, (id.clone(), kind));
        out.event(ChatEvent::Pending { request });
    }
}

impl CodexProvider {
    fn handle_elicitation(&mut self, id: &Value, params: &Value, out: &mut ProviderOutput) {
        let key = codex_elicitation::request_key(id);
        if !self.seen_elicitations.insert(key.clone()) {
            return;
        }
        codex_elicitation::log_request(id, params);
        let parsed = if params["threadId"].as_str() != self.thread_id.as_deref()
            || self.thread_id.is_none()
        {
            Err("MCP elicitation belongs to another thread")
        } else if !self.elicitation_ui {
            Err("MCP elicitation cancelled: this session has no interactive UI")
        } else {
            McpElicitation::parse(params)
        };
        let (elicitation, form) = match parsed {
            Ok(parsed) => parsed,
            Err(reason) => {
                log::warn!("MCP elicitation id={id} client failure: {reason}");
                out.upsert(self.error_item(format!(
                    "MCP · {} ({}): {reason}",
                    params["serverName"].as_str().unwrap_or("unknown server"),
                    params["mode"].as_str().unwrap_or("unknown mode"),
                )));
                out.write(codex_elicitation::cancelled(id));
                return;
            }
        };
        let request = PendingRequest {
            id: key.clone(),
            title: format!("MCP · {}", elicitation.server),
            detail: params["message"].as_str().map(String::from),
            format: DetailFormat::Text,
            kind: PendingKind::Elicitation {
                server_name: elicitation.server.clone(),
                elicitation: form,
            },
        };
        self.requests
            .insert(key, (id.clone(), ServerRequest::Elicitation(elicitation)));
        out.event(ChatEvent::Pending { request });
    }

    fn cancel_elicitations(&mut self, reason: &str, out: &mut ProviderOutput) {
        let keys: Vec<_> = self
            .requests
            .iter()
            .filter_map(|(key, (_, kind))| {
                matches!(kind, ServerRequest::Elicitation(_)).then_some(key.clone())
            })
            .collect();
        for key in keys {
            if let Some((id, ServerRequest::Elicitation(elicitation))) = self.requests.remove(&key)
            {
                elicitation.log_resolution(&key, reason);
                out.write(codex_elicitation::cancelled(&id));
                out.upsert(self.error_item(format!("MCP elicitation cancelled: {reason}")));
                out.event(ChatEvent::Resolved { id: key });
            }
        }
    }

    fn register_async_questions(&mut self, item: &Value, out: &mut ProviderOutput) {
        let (Some(message_id), Some(asked)) = (item["id"].as_str(), item["questions"].as_array())
        else {
            return;
        };
        let key = format!("async:{message_id}");
        if item["type"] != "agentMessage" || asked.is_empty() || self.requests.contains_key(&key) {
            return;
        }
        let questions: Vec<Question> = asked
            .iter()
            .enumerate()
            .map(|(index, question)| map_async_question(message_id, index, question))
            .collect();
        let identities = questions
            .iter()
            .map(|question| (question.id.clone(), question.question.clone()))
            .collect();
        self.requests.insert(
            key.clone(),
            (Value::Null, ServerRequest::AsyncQuestion(identities)),
        );
        out.event(ChatEvent::Pending {
            request: PendingRequest {
                id: key,
                title: "Codex has a question".into(),
                detail: None,
                format: DetailFormat::Text,
                kind: PendingKind::Question { questions },
            },
        });
    }

    /// A new turn supersedes unanswered async questions, as in the Codex TUI.
    fn drop_async_questions(&mut self, out: &mut ProviderOutput) {
        let keys: Vec<String> = self
            .requests
            .iter()
            .filter(|(_, (_, kind))| matches!(kind, ServerRequest::AsyncQuestion(_)))
            .map(|(key, _)| key.clone())
            .collect();
        for id in keys {
            self.requests.remove(&id);
            out.event(ChatEvent::Resolved { id });
        }
    }
}

impl ChatProvider for CodexProvider {
    fn set_headless(&mut self) {
        self.elicitation_ui = false;
    }

    fn shutdown(&mut self, reason: &str, out: &mut ProviderOutput) {
        self.cancel_elicitations(reason, out);
    }

    fn restore_selection(&mut self, selection: super::preferences::ModelSelection) {
        self.controls.model = selection.model;
        self.controls.effort = selection.effort;
        self.selection_restored = true;
    }

    fn works_between_turns(&self, _now: std::time::SystemTime) -> bool {
        !self.running_commands.is_empty() || !self.running_subagents.is_empty()
    }

    /// Every turn names both, so Codex itself refuses the first one when it does not offer them.
    fn require_selection(&mut self, selection: super::preferences::ModelSelection) {
        self.effort_of_other_model = selection.model.is_some() && selection.effort.is_none();
        self.controls.model = selection.model.or(self.controls.model.take());
        self.controls.effort = selection.effort.or(self.controls.effort.take());
        self.selection_restored = self.controls.model.is_some();
        self.effort_required = self.controls.effort.is_some();
    }

    fn fork(&mut self, item_id: &str, out: &mut ProviderOutput) -> Result<(), String> {
        if self.busy {
            return Err("Stop the agent before forking".into());
        }
        let turn = self
            .user_turns
            .get(item_id)
            .ok_or("This message has no fork point")?;
        let index = self
            .turns
            .iter()
            .position(|id| id == turn)
            .ok_or("Unknown turn")?;
        let mut params = self.thread_params();
        let method = if index == 0 {
            "thread/start"
        } else {
            params["threadId"] = json!(self.thread_id);
            params["lastTurnId"] = json!(self.turns[index - 1]);
            "thread/fork"
        };
        self.call(out, Call::Fork(index), method, params);
        self.busy = true;
        out.status(ChatStatus::Busy);
        Ok(())
    }
    fn start(&mut self, out: &mut ProviderOutput) {
        let mut params = initialize_params();
        if self.elicitation_ui {
            params["capabilities"]["extensions"] = json!({ "openai/form": {} });
        }
        self.call(out, Call::Initialize, "initialize", params);
    }

    fn handle_line(&mut self, line: &str, snapshot: &ChatSnapshot, out: &mut ProviderOutput) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match (&message["id"], message["method"].as_str()) {
            (Value::Null, Some(method)) => {
                self.handle_notification(method, &message["params"], snapshot, out)
            }
            (id, Some(method)) => {
                self.handle_request(id, method, &message["params"], snapshot, out)
            }
            (id, None) => {
                if let Some(id) = id.as_u64() {
                    self.handle_response(id, &message, out);
                }
            }
        }
    }

    fn send(
        &mut self,
        text: &str,
        images: &[ChatImage],
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        self.ensure_thread()?;
        let image_paths = images
            .iter()
            .map(|image| sent_images::store(&sent_images::root(), image))
            .collect::<Result<Vec<_>, _>>()?;
        let input = [self.take_context(), self.user_input(text, &image_paths)].concat();
        self.drop_async_questions(out);
        if self.busy {
            let id = format!("queued-{}", uuid::Uuid::new_v4());
            let item = ChatItem::new(id, ItemKind::User, text)
                .with_images(&image_paths)
                .with_status(QUEUED);
            out.upsert(item.clone());
            self.queued.push_back(QueuedInput {
                item,
                action: QueuedAction::Message(input),
                text: text.to_string(),
                image_paths,
                held: false,
            });
            return Ok(());
        }
        self.start_turn(input, None, out);
        Ok(())
    }

    fn steer(&mut self, text: &str, out: &mut ProviderOutput) -> Result<(), String> {
        if !self.busy {
            return self.send(text, &[], out);
        }
        let context = self.take_context();
        let input = [context.clone(), self.user_input(text, &[])].concat();
        let steered = self.steer_input(input, out);
        if steered.is_err() {
            self.restore_context(context);
        }
        steered
    }

    fn steer_queued(&mut self, item_id: &str, out: &mut ProviderOutput) -> Result<(), String> {
        let index = self.queued_index(item_id)?;
        match &self.queued[index].action {
            QueuedAction::Message(input) => self.steer_input(input.clone(), out)?,
            QueuedAction::Compact => self.start_compaction(out),
        }
        let queued = self.queued.remove(index).unwrap();
        out.event(ChatEvent::Remove { id: queued.item.id });
        Ok(())
    }

    fn unqueue(&mut self, item_id: &str, out: &mut ProviderOutput) -> Result<(), String> {
        let index = self.queued_index(item_id)?;
        let removed = self.queued.remove(index).unwrap();
        self.restore_context(queued_context(&removed.action));
        out.event(ChatEvent::Remove { id: item_id.into() });
        Ok(())
    }

    fn hold_queued(&mut self, item_id: &str, _out: &mut ProviderOutput) -> Result<String, String> {
        let index = self.queued_index(item_id)?;
        let queued = &mut self.queued[index];
        if matches!(queued.action, QueuedAction::Compact) {
            return Err("A queued compaction cannot be edited".into());
        }
        queued.held = true;
        Ok(queued.text.clone())
    }

    fn release_queued(
        &mut self,
        item_id: &str,
        edit: &QueuedEdit,
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        let index = self.queued_index(item_id)?;
        if edit.steer && self.busy && self.turn_id.is_none() {
            return Err(STARTING_TURN.into());
        }
        if let Some(text) = &edit.text {
            let context = queued_context(&self.queued[index].action);
            let input = [
                context,
                self.user_input(text, &self.queued[index].image_paths),
            ]
            .concat();
            let queued = &mut self.queued[index];
            queued.item.text = text.clone();
            queued.action = QueuedAction::Message(input);
            queued.text = text.clone();
            out.upsert(queued.item.clone());
        }
        self.queued[index].held = false;
        if !self.busy {
            self.run_next_queued(out);
        } else if edit.steer {
            self.steer_queued(item_id, out)?;
        }
        Ok(())
    }

    fn add_context(&mut self, context: String) {
        self.context.push(context);
    }

    fn interrupt(&mut self, out: &mut ProviderOutput) {
        self.cancel_elicitations("turn interrupted", out);
        if let (Some(thread_id), Some(turn_id)) = (self.thread_id.clone(), self.turn_id.clone()) {
            self.call(
                out,
                Call::Ignore,
                "turn/interrupt",
                json!({ "threadId": thread_id, "turnId": turn_id }),
            );
        }
    }

    fn configure(&mut self, setting: &ChatSetting, out: &mut ProviderOutput) -> Result<(), String> {
        match setting {
            ChatSetting::Hooks => {
                if !self
                    .controls
                    .hooks
                    .as_ref()
                    .is_some_and(|hooks| hooks.loading)
                {
                    self.refresh_hooks(out);
                }
                return Ok(());
            }
            ChatSetting::Mcp => {
                if !self.controls.mcp.as_ref().is_some_and(|mcp| mcp.loading) {
                    self.refresh_mcp(out);
                }
                return Ok(());
            }
            ChatSetting::McpServer(setting) => {
                self.change_mcp_server(setting, out);
                return Ok(());
            }
            ChatSetting::McpReconnectAll => {
                self.reload_mcp_servers(out);
                return Ok(());
            }
            ChatSetting::Hook(setting) => {
                let hooks = self
                    .controls
                    .hooks
                    .as_ref()
                    .ok_or("Load hooks before changing them")?;
                let params = codex_hooks::write_params(hooks, setting)?;
                let hooks = self.controls.hooks.as_mut().unwrap();
                hooks.loading = true;
                hooks.error = None;
                out.controls(&self.controls);
                self.call(out, Call::HookWrite, "config/batchWrite", params);
                return Ok(());
            }
            ChatSetting::Model(model) => {
                self.selection_restored = true;
                self.controls.model = Some(model.clone());
                self.drop_unsupported_effort();
            }
            ChatSetting::Effort(effort) => {
                self.selection_restored = true;
                self.controls.effort = Some(effort.clone());
            }
            ChatSetting::Mode(mode) => {
                if !self.controls.modes.iter().any(|m| &m.id == mode) {
                    return Err(format!("Unknown mode: {mode}"));
                }
                self.controls.mode = Some(mode.clone());
            }
        }
        out.controls(&self.controls);
        Ok(())
    }

    fn compact(
        &mut self,
        instructions: Option<&str>,
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        if instructions.is_some_and(|text| !text.trim().is_empty()) {
            return Err("Codex compacts without custom instructions".into());
        }
        self.ensure_thread()?;
        if self.busy {
            let id = format!("queued-{}", uuid::Uuid::new_v4());
            let item = ChatItem::new(id, ItemKind::User, "/compact").with_status(QUEUED);
            out.upsert(item.clone());
            self.queued.push_back(QueuedInput {
                item,
                action: QueuedAction::Compact,
                text: String::new(),
                image_paths: Vec::new(),
                held: false,
            });
            return Ok(());
        }
        self.start_compaction(out);
        Ok(())
    }

    fn review(&mut self, target: &ReviewTarget, out: &mut ProviderOutput) -> Result<(), String> {
        let thread_id = self
            .thread_id
            .clone()
            .ok_or("Codex conversation is not ready yet")?;
        if self.busy {
            return Err("Wait for the current turn to finish before starting a review".into());
        }
        self.call(
            out,
            Call::Review,
            "review/start",
            json!({ "threadId": thread_id, "target": target, "delivery": "inline" }),
        );
        out.starts_turn = true;
        self.busy = true;
        out.status(ChatStatus::Busy);
        Ok(())
    }

    fn refresh_usage(&mut self, out: &mut ProviderOutput) -> Result<(), String> {
        self.call(out, Call::RateLimits, "account/rateLimits/read", json!({}));
        Ok(())
    }

    fn respond(
        &mut self,
        request_id: &str,
        response: &ChatResponse,
        snapshot: &ChatSnapshot,
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        let (id, kind) = self
            .requests
            .get(request_id)
            .ok_or("That request is no longer pending")?;
        let reply = match kind {
            ServerRequest::Command {
                amendment: Some(amendment),
            } if response.decision.as_deref() == Some(ALWAYS_ALLOW_COMMAND) => json!({
                "id": id,
                "result": { "decision": { "acceptWithExecpolicyAmendment": { "execpolicy_amendment": amendment } } },
            }),
            ServerRequest::Command { .. } | ServerRequest::FileChange => {
                let decision = response.decision.as_deref().unwrap_or("decline");
                json!({ "id": id, "result": { "decision": decision } })
            }
            ServerRequest::Question { item, questions } => {
                let shown = questions
                    .iter()
                    .map(|question| shown_answer(question, &response.answers))
                    .collect();
                finish_question(snapshot, item, Some(shown), out);
                let answers: serde_json::Map<String, Value> = response
                    .answers
                    .iter()
                    .map(|(question, answers)| (question.clone(), json!({ "answers": answers })))
                    .collect();
                json!({ "id": id, "result": { "answers": answers } })
            }
            ServerRequest::AsyncQuestion(questions) => {
                let reply = async_question_reply(questions, &response.answers);
                self.requests.remove(request_id);
                out.event(ChatEvent::Resolved {
                    id: request_id.to_string(),
                });
                return match reply {
                    Some(reply) => self.send(&reply, &[], out),
                    None => Ok(()),
                };
            }
            ServerRequest::Unsupported => json!({
                "id": id,
                "error": { "code": UNSUPPORTED, "message": "Not supported by WorktreeManager chat" },
            }),
            ServerRequest::Elicitation(elicitation) => {
                let response = response
                    .elicitation
                    .as_ref()
                    .ok_or("Missing MCP elicitation response")?;
                let result = elicitation.response(response)?;
                elicitation.log_resolution(request_id, result["action"].as_str().unwrap());
                json!({ "id": id, "result": result })
            }
        };
        self.requests.remove(request_id);
        out.write(reply);
        out.event(ChatEvent::Resolved {
            id: request_id.to_string(),
        });
        Ok(())
    }

    fn unattended_response(&self, default: PendingDefault) -> ChatResponse {
        let decision = match default {
            PendingDefault::Allow => "accept",
            PendingDefault::Deny => "decline",
        };
        ChatResponse {
            decision: Some(decision.into()),
            ..Default::default()
        }
    }
}

fn usage_window(id: &str, window: &Value) -> Option<UsageWindow> {
    Some(UsageWindow {
        id: id.to_string(),
        label: window_label(window["windowDurationMins"].as_u64()),
        used_percent: window["usedPercent"].as_f64()?,
        resets_at: window["resetsAt"].as_i64(),
    })
}

static APP_VERSION: OnceLock<&'static str> = OnceLock::new();

/// The version of the app, which this crate cannot read from its own manifest.
pub fn set_app_version(version: &'static str) {
    let _ = APP_VERSION.set(version);
}

/// How WorktreeManager introduces itself to `codex app-server`.
pub(crate) fn initialize_params() -> Value {
    let version = APP_VERSION.get().unwrap_or(&env!("CARGO_PKG_VERSION"));
    json!({
        "clientInfo": { "name": "worktreemanager", "title": "WorktreeManager", "version": version },
        "capabilities": { "experimentalApi": true, "requestAttestation": false },
    })
}

pub(crate) fn window_label(minutes: Option<u64>) -> String {
    match minutes {
        Some(10_080) => "Weekly limit".into(),
        Some(minutes) if minutes % 1_440 == 0 => format!("{}-day limit", minutes / 1_440),
        Some(minutes) if minutes % 60 == 0 => format!("{}-hour limit", minutes / 60),
        Some(minutes) => format!("{minutes}-minute limit"),
        None => "Usage limit".into(),
    }
}

/// Why Codex's service refused the turn. Its error names the kind, alone or with details.
fn refusal(error: &Value) -> Option<BlockKind> {
    let info = &error["codexErrorInfo"];
    let details = info.as_object().and_then(|info| info.keys().next());
    match info.as_str().or(details.map(String::as_str))? {
        "unauthorized" => Some(BlockKind::SignedOut),
        "usageLimitExceeded"
        | "rateLimitExceeded"
        | "apiKeySpendLimitExceeded"
        | "projectSpendLimitExceeded"
        | "organizationSpendLimitExceeded"
        | "gatewaySpendLimitExceeded" => Some(BlockKind::UsageLimit),
        _ => None,
    }
}

fn fail(out: &mut ProviderOutput, message: String) {
    out.status(ChatStatus::Failed { message });
}

fn request_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn delta(
    params: &Value,
    kind: ItemKind,
    field: DeltaField,
    snapshot: &ChatSnapshot,
    out: &mut ProviderOutput,
) {
    let (Some(id), Some(text)) = (params["itemId"].as_str(), params["delta"].as_str()) else {
        return;
    };
    if snapshot.item(id).is_none() {
        let mut item = ChatItem::new(id, kind, "");
        if kind == ItemKind::Reasoning {
            item.status = Some("inProgress".into());
        }
        out.upsert(item);
    }
    out.event(ChatEvent::Delta {
        id: id.to_string(),
        field,
        delta: text.to_string(),
    });
}

fn approval_decisions() -> PendingKind {
    PendingKind::Approval {
        feedback: false,
        editable_plan: false,
        decisions: vec![
            Decision::new("accept", "Approve"),
            Decision::new("acceptForSession", "Approve for session"),
            Decision::new("decline", "Reject"),
            Decision::new("cancel", "Reject and stop"),
        ],
    }
}

fn join_detail<const N: usize>(parts: [Option<String>; N]) -> Option<String> {
    let text = parts
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then_some(text)
}

fn map_question(question: &Value) -> Question {
    Question {
        id: question["id"].as_str().unwrap_or_default().to_string(),
        header: question["header"].as_str().unwrap_or_default().to_string(),
        question: question["question"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        options: question["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|option| QuestionOption {
                label: option["label"].as_str().unwrap_or_default().to_string(),
                description: option["description"].as_str().map(String::from),
            })
            .collect(),
        allow_other: question["isOther"] == true,
        multi_select: false,
        secret: question["isSecret"] == true,
    }
}

const SECRET_ANSWER: &str = "••••••";

fn question_item(id: &str, questions: &[Question]) -> ChatItem {
    let mut item = ChatItem::new(id, ItemKind::Question, "").with_status("inProgress");
    item.questions = questions
        .iter()
        .map(|question| AskedQuestion {
            header: question.header.clone(),
            question: question.question.clone(),
            answer: None,
        })
        .collect();
    item
}

fn shown_answer(question: &Question, answers: &HashMap<String, Vec<String>>) -> Option<String> {
    let answer = answers
        .get(&question.id)
        .filter(|answer| !answer.is_empty())?;
    Some(if question.secret {
        SECRET_ANSWER.into()
    } else {
        answer.join(", ")
    })
}

/// Answered with one entry per question, or stopped without answers.
fn finish_question(
    snapshot: &ChatSnapshot,
    id: &str,
    answers: Option<Vec<Option<String>>>,
    out: &mut ProviderOutput,
) {
    if let Some(mut item) = snapshot.item(id).cloned() {
        item.status = Some(
            if answers.is_some() {
                "completed"
            } else {
                "stopped"
            }
            .into(),
        );
        for (question, answer) in item.questions.iter_mut().zip(answers.into_iter().flatten()) {
            question.answer = answer;
        }
        out.keep(item);
    }
}

const REPLY_OPEN: &str = "<send_user_message_question_reply>";
const REPLY_CLOSE: &str = "</send_user_message_question_reply>";

/// Mirrors the Codex TUI: the question id is `["request_user_input_async", item id, index]` and
/// every option is a plain string; free text is always allowed.
fn map_async_question(message_id: &str, index: usize, question: &Value) -> Question {
    let title: String = question["title"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(512)
        .collect();
    Question {
        id: json!(["request_user_input_async", message_id, index]).to_string(),
        header: String::new(),
        question: title.replace(['\n', '\r'], " "),
        options: question["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(32)
            .map(|label| QuestionOption {
                label: label.to_string(),
                description: None,
            })
            .collect(),
        allow_other: true,
        multi_select: false,
        secret: false,
    }
}

fn async_question_reply(
    questions: &[(String, String)],
    answers: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let replies: Vec<Value> = questions
        .iter()
        .filter_map(|(id, question)| {
            let answer = answers.get(id)?.join(", ");
            let answer = answer.trim();
            (!answer.is_empty())
                .then(|| json!({ "answer": answer, "question": question, "questionItemId": id }))
        })
        .collect();
    (!replies.is_empty()).then(|| format!("{REPLY_OPEN}\n{}\n{REPLY_CLOSE}", Value::from(replies)))
}

/// Shows a reply envelope the way the Codex TUI does: the quoted question, then the answer.
fn reply_display_text(text: &str) -> Option<String> {
    let json = text
        .trim()
        .strip_prefix(REPLY_OPEN)?
        .strip_suffix(REPLY_CLOSE)?;
    let replies = match serde_json::from_str::<Value>(json).ok()? {
        Value::Array(replies) => replies,
        reply => vec![reply],
    };
    let text = replies
        .iter()
        .map(|reply| {
            format!(
                "> {}\n\n{}",
                reply["question"].as_str().unwrap_or_default(),
                reply["answer"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    (!replies.is_empty()).then_some(text)
}

fn status_of(item: &Value) -> String {
    item["status"].as_str().unwrap_or("completed").to_string()
}

fn pretty(value: &Value) -> Option<String> {
    (!value.is_null()).then(|| serde_json::to_string_pretty(value).unwrap_or_default())
}

fn accepts_images(model: &Value) -> bool {
    model["inputModalities"]
        .as_array()
        .map_or(true, |modalities| modalities.iter().any(|m| m == "image"))
}

pub(crate) fn thread_items(thread: &Value) -> Vec<ChatItem> {
    thread["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|turn| {
            let items = turn["items"].as_array().into_iter().flatten();
            items
                .flat_map(|item| shell_rows(item).into_iter().chain(map_item(item)))
                .chain(interrupted_marker(turn))
        })
        .collect()
}

fn interrupted_marker(turn: &Value) -> Option<ChatItem> {
    let id = turn["id"]
        .as_str()
        .filter(|_| turn["status"] == "interrupted")?;
    Some(ChatItem::interrupted(format!("interrupted-{id}")))
}

fn command_activity(item: &Value) -> Option<CommandActivity> {
    let actions = item["commandActions"].as_array()?;
    match actions.first()?["type"].as_str()? {
        "read" => actions
            .iter()
            .map(|action| {
                if action["type"] != "read" {
                    return None;
                }
                action["path"]
                    .as_str()
                    .filter(|path| !path.is_empty())
                    .map(String::from)
            })
            .collect::<Option<Vec<_>>>()
            .map(|paths| CommandActivity::Read { paths }),
        "search" | "listFiles"
            if actions
                .iter()
                .all(|action| matches!(action["type"].as_str(), Some("search" | "listFiles"))) =>
        {
            Some(CommandActivity::Search)
        }
        _ => None,
    }
}

fn is_context(part: &Value) -> bool {
    part["text"].as_str().is_some_and(shell::is_context)
}

/// The commands the user ran that a queued message carries, kept when it is edited.
fn queued_context(action: &QueuedAction) -> Vec<Value> {
    let QueuedAction::Message(input) = action else {
        return Vec::new();
    };
    input_context(input)
}

fn input_context(input: &[Value]) -> Vec<Value> {
    input
        .iter()
        .filter(|part| is_context(part))
        .cloned()
        .collect()
}

fn message_with_image_count(text: &str, images: usize) -> String {
    match images {
        0 => text.to_string(),
        1 => format!("{text} (1 image)").trim_start().to_string(),
        _ => format!("{text} ({images} images)").trim_start().to_string(),
    }
}

/// The rows of the commands the user ran that a message carried.
fn shell_rows(item: &Value) -> Vec<ChatItem> {
    let id = item["id"].as_str().unwrap_or_default();
    item["content"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|_| item["type"] == "userMessage")
        .filter_map(|(index, part)| {
            shell::from_context(format!("{id}-shell-{index}"), part["text"].as_str()?)
        })
        .collect()
}

pub(super) fn map_item(item: &Value) -> Option<ChatItem> {
    let id = item["id"].as_str()?;
    let text = |key: &str| item[key].as_str().unwrap_or_default().to_string();
    let mapped = match item["type"].as_str()? {
        "userMessage" => {
            let text = item["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| !is_context(part))
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let text = reply_display_text(&text).unwrap_or(text);
            let parts = item["content"].as_array().into_iter().flatten();
            let images: Vec<PathBuf> = parts
                .clone()
                .filter(|part| part["type"] == "localImage")
                .filter_map(|part| part["path"].as_str().map(PathBuf::from))
                .inspect(|path| sent_images::keep_saved(path))
                .collect();
            let all = parts
                .filter(|part| matches!(part["type"].as_str(), Some("localImage" | "image")))
                .count();
            let unshown = all - images.len();
            ChatItem::new(id, ItemKind::User, user_display_text(&text, unshown))
                .with_images(&images)
        }
        "agentMessage" => ChatItem::new(id, ItemKind::Assistant, text("text")),
        "reasoning" => {
            let summary = item["summary"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n\n");
            ChatItem::new(id, ItemKind::Reasoning, summary)
        }
        "plan" => ChatItem::new(id, ItemKind::Notice, text("text")).titled("Plan"),
        "commandExecution" => {
            let mut command = ChatItem::new(id, ItemKind::Command, "")
                .titled(text("command"))
                .with_detail(item["aggregatedOutput"].as_str().map(String::from))
                .with_status(status_of(item))
                .with_subagent_launch();
            command.command_activity = command_activity(item);
            command
        }
        "fileChange" => {
            let changes = item["changes"].as_array().cloned().unwrap_or_default();
            let paths = changes
                .iter()
                .filter_map(|change| change["path"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let diff = changes
                .iter()
                .map(|change| {
                    format!(
                        "--- {}\n{}",
                        change["path"].as_str().unwrap_or_default(),
                        change["diff"].as_str().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let title = match changes.len() {
                1 => "Edited 1 file".to_string(),
                n => format!("Edited {n} files"),
            };
            ChatItem::new(id, ItemKind::FileChange, paths)
                .titled(title)
                .with_detail(Some(diff))
                .with_status(status_of(item))
        }
        "mcpToolCall" => {
            let output = pretty(&item["result"]["content"])
                .or_else(|| item["error"]["message"].as_str().map(String::from));
            ChatItem::new(id, ItemKind::Tool, "")
                .titled(format!("{} · {}", text("server"), text("tool")))
                .with_detail(join_detail([pretty(&item["arguments"]), output]))
                .with_status(status_of(item))
        }
        "dynamicToolCall" => ChatItem::new(id, ItemKind::Tool, "")
            .titled(text("tool"))
            .with_detail(pretty(&item["arguments"]))
            .with_status(status_of(item)),
        "webSearch" => ChatItem::new(id, ItemKind::Tool, text("query")).titled("Web search"),
        "contextCompaction" => ChatItem::new(id, ItemKind::Notice, "Context compacted"),
        "enteredReviewMode" => {
            ChatItem::new(id, ItemKind::Notice, text("review")).titled("Reviewing")
        }
        "exitedReviewMode" => ChatItem::new(id, ItemKind::Review, text("review")).titled("Review"),
        _ => return None,
    };
    Some(mapped)
}

fn api_retry(error: &Value) -> ApiRetry {
    let info = &error["codexErrorInfo"];
    let kind = info
        .as_str()
        .or_else(|| info.as_object()?.keys().next().map(String::as_str));
    ApiRetry {
        attempt: None,
        max_retries: None,
        reason: kind.filter(|kind| *kind != "other").map(spaced_words),
    }
}

fn spaced_words(camel_case: &str) -> String {
    camel_case
        .chars()
        .flat_map(|c| {
            let space = c.is_uppercase().then_some(' ');
            space.into_iter().chain(c.to_lowercase())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAUNCH: &str = r#"{"data":{"agent":"codex","continued":false,"conversationId":"th2","sessionId":"s2","subagent":true,"tab":"a1","taskId":"t2"},"ok":true}"#;

    #[test]
    fn codex_is_told_the_version_of_the_app() {
        set_app_version("1.2.3");
        assert_eq!(initialize_params()["clientInfo"]["version"], "1.2.3");
    }

    #[test]
    fn command_reads_keep_paths_in_live_and_restored_items() {
        let (mut provider, mut snapshot) = ready(None);
        provider.thread_id = Some("th1".into());
        let mut item = json!({
            "id": "read",
            "type": "commandExecution",
            "command": "cat a.txt && cat b.txt",
            "status": "inProgress",
            "commandActions": [
                {"type": "read", "command": "cat a.txt", "path": "/wt/a.txt", "name": "a.txt"},
                {"type": "read", "command": "cat b.txt", "path": "/wt/b.txt", "name": "b.txt"}
            ]
        });
        let activity = json!({"kind": "read", "paths": ["/wt/a.txt", "/wt/b.txt"]});
        feed(
            &mut provider,
            &mut snapshot,
            json!({"method": "item/started", "params": {"threadId": "th1", "item": item}}),
        );
        let started = serde_json::to_value(&snapshot.items[0]).unwrap();
        assert_eq!(started["kind"], "command");
        assert_eq!(started["commandActivity"], activity);

        item["status"] = json!("completed");
        item["aggregatedOutput"] = json!("file contents");
        feed(
            &mut provider,
            &mut snapshot,
            json!({"method": "item/completed", "params": {"threadId": "th1", "item": item}}),
        );
        let restored = thread_items(&json!({"turns": [{"items": [item]}]}));
        assert_eq!(restored, snapshot.items);
        let completed = serde_json::to_value(&restored[0]).unwrap();
        assert_eq!(completed["commandActivity"], activity);
        assert_eq!(completed["detail"], "file contents");
    }

    #[test]
    fn a_subagent_launch_command_links_the_chat_it_started_live_and_restored() {
        let (mut provider, mut snapshot) = ready(None);
        provider.thread_id = Some("th1".into());
        let item = json!({
            "id": "launch", "type": "commandExecution", "status": "completed",
            "command": "wtm task chat t2 --agent codex --message hi --subagent",
            "aggregatedOutput": LAUNCH,
        });
        feed(
            &mut provider,
            &mut snapshot,
            json!({"method": "item/completed", "params": {"threadId": "th1", "item": item}}),
        );
        let launch = snapshot.items[0].subagent_launch.clone().unwrap();
        assert_eq!((launch.task_id.as_str(), launch.tab.as_str()), ("t2", "a1"));
        let restored = thread_items(&json!({"turns": [{"items": [item]}]}));
        assert_eq!(restored, snapshot.items);
    }

    #[test]
    fn searches_and_file_listings_have_search_activity() {
        for actions in [
            json!([{"type": "search", "command": "rg pattern", "query": "pattern"}]),
            json!([{"type": "listFiles", "command": "rg --files"}]),
            json!([{"type": "listFiles"}, {"type": "search"}]),
        ] {
            let item = map_item(&json!({
                "id": "search", "type": "commandExecution", "commandActions": actions
            }))
            .unwrap();
            assert_eq!(
                serde_json::to_value(item).unwrap()["commandActivity"],
                json!({"kind": "search"})
            );
        }
    }

    #[test]
    fn old_commands_without_action_metadata_keep_their_serialized_shape() {
        let item = json!({
            "id": "old", "type": "commandExecution", "command": "cat a.txt", "status": "completed"
        });
        let restored = thread_items(&json!({"turns": [{"items": [item]}]}));
        assert_eq!(
            serde_json::to_value(&restored[0]).unwrap(),
            json!({"id": "old", "kind": "command", "text": "", "title": "cat a.txt", "status": "completed"})
        );
    }

    #[test]
    fn incomplete_or_mixed_action_metadata_leaves_a_generic_command() {
        for actions in [
            json!({"type": "read"}),
            json!([]),
            json!([null]),
            json!([{"type": "unknown"}]),
            json!([{"type": "read"}]),
            json!([{"type": "read", "path": ""}]),
            json!([{"type": "read", "path": "/wt/a.txt"}, {"type": "unknown"}]),
            json!([{"type": "search"}, {"type": "read", "path": "/wt/a.txt"}]),
        ] {
            let item = map_item(&json!({
                "id": "generic", "type": "commandExecution", "commandActions": actions
            }))
            .unwrap();
            assert_eq!(item.kind, ItemKind::Command);
            assert_eq!(item.command_activity, None, "{actions}");
        }
    }

    pub(super) fn feed(
        provider: &mut CodexProvider,
        snapshot: &mut ChatSnapshot,
        line: Value,
    ) -> ProviderOutput {
        let mut out = ProviderOutput::default();
        provider.handle_line(&line.to_string(), snapshot, &mut out);
        for event in &out.events {
            snapshot.apply(event);
        }
        out
    }

    pub(super) fn written(out: &ProviderOutput) -> Vec<Value> {
        out.writes
            .iter()
            .map(|w| serde_json::from_str(w).unwrap())
            .collect()
    }

    fn request(out: &ProviderOutput, method: &str) -> Value {
        written(out)
            .into_iter()
            .find(|w| w["method"] == method)
            .unwrap_or_else(|| panic!("no {method} in {:?}", out.writes))
    }

    const THREAD_CALL: u64 = 5;

    fn ready(resume: Option<&str>) -> (CodexProvider, ChatSnapshot) {
        let mut provider = CodexProvider::new(
            "/wt/a".into(),
            vec!["/wt/b".into()],
            resume.map(String::from),
        );
        let mut snapshot = ChatSnapshot::new(1);
        let mut out = ProviderOutput::default();
        provider.start(&mut out);
        assert_eq!(written(&out)[0]["method"], "initialize");
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 1, "result": {} }),
        );
        let writes = written(&out);
        assert_eq!(writes[0]["method"], "initialized");
        assert_eq!(writes[1]["method"], "account/read");
        (provider, snapshot)
    }

    #[test]
    fn unauthenticated_account_fails_instead_of_starting_a_thread() {
        let (mut provider, mut snapshot) = ready(None);
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 2, "result": { "account": null, "requiresOpenaiAuth": true } }),
        );
        assert!(out.writes.is_empty());
        assert!(matches!(snapshot.status, ChatStatus::Failed { .. }));
        assert_eq!(out.blocked, Some(BlockKind::SignedOut));
    }

    #[test]
    fn starts_with_peer_repos_writable_and_remembers_the_thread() {
        let (mut provider, mut snapshot) = ready(None);
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 2, "result": { "account": { "type": "chatgpt" }, "requiresOpenaiAuth": true } }),
        );
        request(&out, "model/list");
        request(&out, "config/read");
        let start = &request(&out, "thread/start");
        assert_eq!(start["params"]["cwd"], "/wt/a");
        let params: Vec<_> = start["params"].as_object().unwrap().keys().collect();
        assert_eq!(
            params,
            ["config", "cwd"],
            "app-server threads start in any folder, a scratch one that is no git repository too"
        );
        assert_eq!(
            start["params"]["config"]["sandbox_workspace_write"]["writable_roots"],
            json!(["/wt/b"])
        );
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": THREAD_CALL, "result": { "thread": { "id": "th1", "status": { "type": "idle" }, "turns": [] } } }),
        );
        assert_eq!(out.conversation.as_deref(), Some("th1"));
        assert_eq!(
            request(&out, "skills/list")["params"]["cwds"],
            json!(["/wt/a"])
        );
        assert_eq!(snapshot.status, ChatStatus::Idle);
    }

    #[test]
    fn a_continued_conversation_seeds_new_threads_before_accepting_messages() {
        let (provider, mut snapshot) = ready(None);
        let mut provider = provider.continuing(Some("<prior_conversation/>".into()));
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 2, "result": { "account": {} } }),
        );
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": THREAD_CALL, "result": { "thread": { "id": "th1", "status": { "type": "idle" }, "turns": [] } } }),
        );
        let inject = request(&out, "thread/inject_items");
        assert_eq!(inject["params"]["threadId"], "th1");
        assert_eq!(
            inject["params"]["items"][0]["content"][0]["text"],
            "<prior_conversation/>"
        );
        assert_eq!(snapshot.status, ChatStatus::Starting);
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": inject["id"], "error": { "code": -32601, "message": "unknown method" } }),
        );
        assert!(out.writes.is_empty());
        assert_eq!(snapshot.status, ChatStatus::Idle);
        assert_eq!(snapshot.items[0].kind, ItemKind::Error);
    }

    #[test]
    fn a_resumed_continuation_already_holds_its_context() {
        let (provider, mut snapshot) = ready(Some("th1"));
        let mut provider = provider.continuing(Some("<prior_conversation/>".into()));
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 2, "result": { "account": {} } }),
        );
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": THREAD_CALL, "result": { "thread": { "id": "th1", "status": { "type": "idle" }, "turns": [] } } }),
        );
        assert!(written(&out)
            .iter()
            .all(|w| w["method"] != "thread/inject_items"));
        assert_eq!(snapshot.status, ChatStatus::Idle);
    }

    #[test]
    fn failed_resume_falls_back_to_a_new_thread() {
        let (mut provider, mut snapshot) = ready(Some("gone"));
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 2, "result": { "account": {} } }),
        );
        assert_eq!(request(&out, "thread/resume")["params"]["threadId"], "gone");
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": THREAD_CALL, "error": { "code": -32600, "message": "no rollout found" } }),
        );
        request(&out, "thread/start");
        assert!(snapshot.items.is_empty());
    }

    #[test]
    fn failed_pinned_resume_keeps_the_saved_conversation() {
        let (provider, mut snapshot) = ready(Some("gone"));
        let mut provider = provider.pinned();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 2, "result": { "account": {} } }),
        );
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": THREAD_CALL, "error": { "code": -32600, "message": "no rollout found" } }),
        );
        assert!(written(&out).iter().all(|m| m["method"] != "thread/start"));
        assert!(out.conversation.is_none());
        assert!(matches!(snapshot.status, ChatStatus::Failed { .. }));
    }

    #[test]
    fn codex_chats_are_not_compacted_when_idle() {
        let (provider, _) = ready(None);
        assert_eq!(provider.prompt_cache_ttl(), None);
    }

    pub(super) fn resumed() -> (CodexProvider, ChatSnapshot) {
        let (mut provider, mut snapshot) = ready(Some("th1"));
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 2, "result": { "account": {} } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": THREAD_CALL, "result": { "thread": {
                "id": "th1",
                "status": { "type": "idle" },
                "turns": [{ "id": "t0", "items": [
                    { "type": "userMessage", "id": "u0", "content": [{ "type": "text", "text": "hi" }] },
                    { "type": "agentMessage", "id": "a0", "text": "hello" },
                    { "type": "hookPrompt", "id": "h0", "fragments": [] },
                ] }],
            } } }),
        );
        (provider, snapshot)
    }

    #[test]
    fn resume_restores_history_without_unknown_items() {
        let (_, snapshot) = resumed();
        let texts: Vec<_> = snapshot.items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, ["hi", "hello"]);
    }

    #[test]
    fn forks_before_the_selected_turn_and_adopts_only_a_verified_truncated_thread() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/started", "params": { "threadId": "th1", "turn": { "id": "t1" } } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/started", "params": { "threadId": "th1", "turn": { "id": "t1" } } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "item/started", "params": { "threadId": "th1", "turnId": "t1", "item": { "type": "userMessage", "id": "u1", "content": [{ "type": "text", "text": "change it" }] } } }),
        );
        let mut out = ProviderOutput::default();
        assert!(provider.fork("u1", &mut out).is_err());
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1" } } }),
        );
        provider.fork("u1", &mut out).unwrap();
        let fork = request(&out, "thread/fork");
        assert_eq!(fork["params"]["threadId"], "th1");
        assert_eq!(fork["params"]["lastTurnId"], "t0");
        let result = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": fork["id"], "result": { "thread": { "id": "th2", "turns": [{ "id": "t0", "items": [{ "type": "userMessage", "id": "u0", "content": [{ "type": "text", "text": "hi" }] }] }] } } }),
        );
        assert_eq!(result.history_result, Some(Ok(())));
        assert_eq!(result.conversation.as_deref(), Some("th2"));
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.items[0].id, "u0");
        assert_eq!(snapshot.status, ChatStatus::Idle);
        assert_eq!(provider.thread_id.as_deref(), Some("th2"));
    }

    #[test]
    fn background_commands_and_subagents_go_on_between_turns_until_they_end() {
        let (mut provider, mut snapshot) = resumed();
        let mut working_after = |method: &str, thread: &str, detail: Value| {
            let mut params = detail;
            params["threadId"] = json!(thread);
            feed(
                &mut provider,
                &mut snapshot,
                json!({ "method": method, "params": params }),
            );
            provider.works_between_turns(std::time::SystemTime::now())
        };
        let command =
            || json!({ "item": { "type": "commandExecution", "id": "c1", "command": "serve" } });
        let turn = || json!({ "turn": { "id": "t1" } });
        assert!(working_after("item/started", "th1", command()));
        assert!(working_after("turn/completed", "th1", turn()));
        assert!(!working_after("item/completed", "th1", command()));

        assert!(working_after("turn/started", "subagent", turn()));
        assert!(working_after("item/completed", "subagent", command()));
        assert!(!working_after("turn/completed", "subagent", turn()));
        assert!(!working_after("item/completed", "th1", json!({})));

        let cut_off = json!({ "item": { "type": "reasoning", "id": "r1" } });
        assert!(!working_after("item/started", "th1", cut_off));
    }

    #[test]
    fn resumed_turns_skip_user_messages_without_a_persistent_id() {
        let (mut provider, _) = resumed();
        let mut out = ProviderOutput::default();
        provider.adopt_thread(
            &json!({"id":"th1", "turns":[{"id":"t0", "items":[{"type":"userMessage"}]}, {"items":[]}]}),
            &mut out,
        );
        assert!(provider.user_turns.is_empty());
        assert_eq!(provider.turns, ["t0"]);
        let mut snapshot = ChatSnapshot::new(1);
        feed(
            &mut provider,
            &mut snapshot,
            json!({"method":"turn/started", "params":{"threadId":"th1", "turn":{}}}),
        );
        assert!(provider.turn_id.is_none());
    }

    #[test]
    fn the_first_message_forks_to_an_empty_conversation_and_keeps_the_original() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider.fork("u0", &mut out).unwrap();
        let fork = request(&out, "thread/start");
        let result = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": fork["id"], "result": { "thread": { "id": "empty-fork", "turns": [] } } }),
        );
        assert_eq!(result.history_result, Some(Ok(())));
        assert!(snapshot.items.is_empty());
        assert_eq!(result.conversation.as_deref(), Some("empty-fork"));
    }

    #[test]
    fn unsupported_or_untruncated_forks_do_not_switch_the_conversation() {
        for reply in [
            json!({ "error": { "code": -32601, "message": "unsupported" } }),
            json!({ "result": { "thread": { "id": "wrong", "turns": [{ "id": "t0", "items": [] }] } } }),
        ] {
            let (mut provider, mut snapshot) = resumed();
            let mut out = ProviderOutput::default();
            provider.fork("u0", &mut out).unwrap();
            let mut reply = reply;
            reply["id"] = request(&out, "thread/start")["id"].clone();
            let result = feed(&mut provider, &mut snapshot, reply);
            assert!(result.history_result.unwrap().is_err());
            assert!(result.conversation.is_none());
            assert_eq!(provider.thread_id.as_deref(), Some("th1"));
            assert_eq!(snapshot.items.len(), 2);
            assert_eq!(snapshot.status, ChatStatus::Idle);
        }
    }

    #[test]
    fn sends_pasted_images_as_local_image_files() {
        let (mut provider, _) = resumed();
        let mut out = ProviderOutput::default();
        let image = ChatImage {
            media_type: "image/png".into(),
            data: "aGk=".into(),
        };
        provider.send("", &[image], &mut out).unwrap();
        let input = &request(&out, "turn/start")["params"]["input"];
        assert_eq!(input.as_array().unwrap().len(), 1);
        assert_eq!(input[0]["type"], "localImage");
        let path = input[0]["path"].as_str().unwrap();
        assert!(path.ends_with(".png"));
        assert!(Path::new(path).starts_with(sent_images::root()));
        assert_eq!(std::fs::read(path).unwrap(), b"hi");
    }

    #[test]
    fn models_without_image_input_refuse_images() {
        assert!(!accepts_images(&json!({ "inputModalities": ["text"] })));
        assert!(accepts_images(
            &json!({ "inputModalities": ["text", "image"] })
        ));
        assert!(accepts_images(&json!({})));
        let user = map_item(&json!({ "type": "userMessage", "id": "u", "content": [
            { "type": "text", "text": "look" }, { "type": "localImage", "path": "/tmp/a.png" },
        ] }))
        .unwrap();
        assert_eq!(user.text, "look");
        assert_eq!(user.images, ["/tmp/a.png"]);
    }

    #[test]
    fn counts_images_it_cannot_show() {
        let user = map_item(&json!({ "type": "userMessage", "id": "u", "content": [
            { "type": "image", "url": "https://example.com/a.png" },
            { "type": "localImage", "path": "/missing/b.png" }, { "type": "localImage" },
        ] }))
        .unwrap();
        assert_eq!(user.text, "[2 images]");
        assert_eq!(user.images, ["/missing/b.png"]);
    }

    #[test]
    fn reasoning_delta_without_start_creates_an_active_block() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "method": "item/reasoning/summaryTextDelta",
                "params": { "threadId": "th1", "itemId": "r1", "delta": "Checking" }
            }),
        );
        let item = snapshot.item("r1").unwrap();
        assert_eq!(item.kind, ItemKind::Reasoning);
        assert_eq!(item.status.as_deref(), Some("inProgress"));
        assert_eq!(item.text, "Checking");
    }

    #[test]
    fn reasoning_lifecycle_starts_before_summary_text() {
        let (mut provider, mut snapshot) = resumed();
        for (method, status) in [
            ("item/started", "inProgress"),
            ("item/completed", "completed"),
        ] {
            feed(
                &mut provider,
                &mut snapshot,
                json!({
                    "method": method,
                    "params": { "threadId": "th1", "item": { "id": "r1", "type": "reasoning", "summary": [] } }
                }),
            );
            let item = snapshot.item("r1").unwrap();
            assert_eq!(item.status.as_deref(), Some(status));
            assert!(item.text.is_empty());
            if status == "inProgress" {
                feed(
                    &mut provider,
                    &mut snapshot,
                    json!({
                        "method": "item/reasoning/summaryTextDelta",
                        "params": { "threadId": "th1", "itemId": "r1", "delta": "Checking" }
                    }),
                );
                assert_eq!(snapshot.item("r1").unwrap().text, "Checking");
            }
        }
    }

    #[test]
    fn streams_a_turn_and_ignores_other_threads_and_garbage() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider.send("edit", &[], &mut out).unwrap();
        let turn = &written(&out)[0];
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["input"][0]["text"], "edit");
        assert_eq!(turn["params"]["summary"], "auto");
        let mut out = ProviderOutput::default();
        provider.send("again", &[], &mut out).unwrap();
        assert!(out.writes.is_empty());
        let mut steer = ProviderOutput::default();
        assert!(provider.steer("again", &mut steer).is_err());

        let mut provider = resumed().0;
        let lines = [
            json!({ "id": 99, "result": { "turn": { "id": "t1" } } }),
            json!({ "method": "turn/started", "params": { "threadId": "th1", "turn": { "id": "t1" } } }),
            json!({ "method": "item/agentMessage/delta", "params": { "threadId": "th1", "itemId": "a1", "delta": "Do" } }),
            json!({ "method": "item/agentMessage/delta", "params": { "threadId": "other", "itemId": "a1", "delta": "XX" } }),
            json!({ "method": "item/agentMessage/delta", "params": { "threadId": "th1", "itemId": "a1", "delta": "ne" } }),
            json!({ "method": "made/up", "params": {} }),
        ];
        provider.calls.insert(
            99,
            Call::Turn {
                context: Vec::new(),
                queued: None,
            },
        );
        for line in lines {
            feed(&mut provider, &mut snapshot, line);
        }
        let mut out = ProviderOutput::default();
        provider.handle_line("{partial", &snapshot, &mut out);
        assert!(out.events.is_empty());
        assert_eq!(snapshot.status, ChatStatus::Busy);
        assert_eq!(snapshot.item("a1").unwrap().text, "Done");
        let mut out = ProviderOutput::default();
        provider.steer("also @src/a.rs", &mut out).unwrap();
        let steer = request(&out, "turn/steer");
        assert_eq!(steer["params"]["expectedTurnId"], "t1");
        assert_eq!(steer["params"]["input"][1]["type"], "mention");
        assert_eq!(steer["params"]["input"][1]["path"], "/wt/a/src/a.rs");

        let mut out = ProviderOutput::default();
        provider.interrupt(&mut out);
        assert_eq!(
            written(&out)[0]["params"],
            json!({ "threadId": "th1", "turnId": "t1" })
        );

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "item/completed", "params": { "threadId": "th1", "item": { "type": "agentMessage", "id": "a1", "text": "Done." } } }),
        );
        let stopped = feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1", "status": "interrupted", "error": null } } }),
        );
        assert!(stopped.interrupted);
        assert_eq!(snapshot.item("a1").unwrap().text, "Done.");
        assert_eq!(snapshot.status, ChatStatus::Idle);
        let marker = snapshot.items.last().unwrap();
        assert_eq!(
            (marker.id.as_str(), marker.text.as_str()),
            ("interrupted-t1", INTERRUPTED_NOTICE)
        );
    }

    fn shell_context(command: &str) -> String {
        let mut row = ChatItem::new("s", ItemKind::Shell, command)
            .with_detail(Some("ok".into()))
            .with_status("completed");
        row.exit_code = Some(0);
        shell::context(&row)
    }

    #[test]
    fn commands_the_user_ran_go_ahead_of_the_next_message_and_return_as_rows() {
        let (mut provider, _) = resumed();
        provider.add_context(shell_context("ls"));
        let mut out = ProviderOutput::default();
        provider.send("why?", &[], &mut out).unwrap();
        let input = request(&out, "turn/start")["params"]["input"].clone();
        assert!(is_context(&input[0]));
        assert_eq!(input[1]["text"], "why?");

        let message = json!({ "type": "userMessage", "id": "u1", "content": input });
        assert_eq!(map_item(&message).unwrap().text, "why?");
        let items = thread_items(&json!({ "turns": [{ "id": "t1", "items": [message] }] }));
        let rows: Vec<(ItemKind, &str, &str)> = items
            .iter()
            .map(|item| (item.kind, item.id.as_str(), item.text.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (ItemKind::Shell, "u1-shell-0", "ls"),
                (ItemKind::User, "u1", "why?")
            ]
        );
    }

    #[test]
    fn queued_and_steered_messages_carry_the_commands_the_user_ran() {
        let (mut provider, mut snapshot) = busy();
        provider.add_context(shell_context("ls"));
        let id = queue(&mut provider, &mut snapshot, "later");
        let edit = QueuedEdit {
            text: Some("edited".into()),
            steer: false,
        };
        provider
            .release_queued(&id, &edit, &mut ProviderOutput::default())
            .unwrap();
        assert!(matches!(
            &provider.queued[0].action,
            QueuedAction::Message(input) if is_context(&input[0]) && input[1]["text"] == "edited"
        ));
        assert!(queued_context(&QueuedAction::Compact).is_empty());

        provider.add_context(shell_context("pwd"));
        let mut out = ProviderOutput::default();
        provider.steer("now", &mut out).unwrap();
        let steer = &request(&out, "turn/steer")["params"]["input"];
        assert!(is_context(&steer[0]));
        assert_eq!(steer[1]["text"], "now");
    }

    #[test]
    fn a_message_that_never_reaches_codex_leaves_the_commands_for_the_next() {
        let (mut provider, _) = resumed();
        provider
            .send("go", &[], &mut ProviderOutput::default())
            .unwrap();
        provider.add_context(shell_context("ls"));
        assert!(provider
            .steer("now", &mut ProviderOutput::default())
            .is_err());
        assert_eq!(provider.context, [shell_context("ls")]);
        let mut out = ProviderOutput::default();
        provider.send("later", &[], &mut out).unwrap();
        assert!(provider.context.is_empty());
        let id = provider.queued[0].item.id.clone();
        provider.unqueue(&id, &mut out).unwrap();
        assert_eq!(provider.context, [shell_context("ls")]);
    }

    fn busy() -> (CodexProvider, ChatSnapshot) {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/started", "params": { "threadId": "th1", "turn": { "id": "t1" } } }),
        );
        (provider, snapshot)
    }

    fn queue(provider: &mut CodexProvider, snapshot: &mut ChatSnapshot, text: &str) -> String {
        let mut out = ProviderOutput::default();
        provider.send(text, &[], &mut out).unwrap();
        assert!(out.writes.is_empty());
        for event in &out.events {
            snapshot.apply(event);
        }
        let item = snapshot.items.last().unwrap();
        assert_eq!(item.status.as_deref(), Some(QUEUED));
        item.id.clone()
    }

    fn user_echo(method: &str, id: &str, text: &str) -> Value {
        json!({ "method": method, "params": { "threadId": "th1", "turnId": "t1", "item": {
            "type": "userMessage", "id": id, "content": [{ "type": "text", "text": text }],
        } } })
    }

    #[test]
    fn queued_messages_start_the_next_turn_unless_removed() {
        let (mut provider, mut snapshot) = busy();
        let first = queue(&mut provider, &mut snapshot, "use rebase");
        let second = queue(&mut provider, &mut snapshot, "and squash");
        assert!(!snapshot
            .items
            .iter()
            .any(|item| item.text == INTERRUPTED_NOTICE));
        let mut out = ProviderOutput::default();
        provider.unqueue(&second, &mut out).unwrap();
        assert_eq!(out.events, [ChatEvent::Remove { id: second.clone() }]);
        assert!(provider.unqueue(&second, &mut out).is_err());

        let next = feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1", "status": "completed" } } }),
        );
        assert!(next.starts_turn);
        assert_eq!(
            request(&next, "turn/start")["params"]["input"][0]["text"],
            "use rebase"
        );
        assert!(snapshot.item(&first).is_none());
        assert_eq!(snapshot.status, ChatStatus::Busy);
    }

    #[test]
    fn a_finished_turn_ends_with_its_duration() {
        let (mut provider, mut snapshot) = busy();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1", "status": "completed", "durationMs": 4200 } } }),
        );
        let summary = snapshot.items.last().unwrap();
        assert_eq!(summary.kind, ItemKind::TurnSummary);
        assert_eq!(summary.duration_ms, Some(4200));
        assert_eq!(summary.cost_usd, None);
    }

    #[test]
    fn a_turn_without_duration_adds_no_summary() {
        let (mut provider, mut snapshot) = busy();
        feed(&mut provider, &mut snapshot, turn_completed());
        assert!(snapshot
            .items
            .iter()
            .all(|item| item.kind != ItemKind::TurnSummary));
    }

    fn turn_completed() -> Value {
        json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1", "status": "completed" } } })
    }

    fn release(
        provider: &mut CodexProvider,
        snapshot: &mut ChatSnapshot,
        id: &str,
        edit: QueuedEdit,
    ) -> ProviderOutput {
        let mut out = ProviderOutput::default();
        provider.release_queued(id, &edit, &mut out).unwrap();
        for event in &out.events {
            snapshot.apply(event);
        }
        out
    }

    #[test]
    fn a_held_message_waits_past_the_turn_end_and_runs_edited_once_released() {
        let (mut provider, mut snapshot) = busy();
        let held = queue(&mut provider, &mut snapshot, "use rebase");
        let mut out = ProviderOutput::default();
        assert_eq!(provider.hold_queued(&held, &mut out).unwrap(), "use rebase");

        let ended = feed(&mut provider, &mut snapshot, turn_completed());
        assert!(!ended.starts_turn);
        assert_eq!(
            snapshot.item(&held).unwrap().status.as_deref(),
            Some(QUEUED)
        );

        let edit = QueuedEdit {
            text: Some("use merge".into()),
            steer: false,
        };
        let released = release(&mut provider, &mut snapshot, &held, edit);
        assert!(released.starts_turn);
        assert_eq!(
            request(&released, "turn/start")["params"]["input"][0]["text"],
            "use merge"
        );
        assert!(snapshot.item(&held).is_none());
    }

    #[test]
    fn releasing_an_edited_message_mid_turn_keeps_it_queued_with_its_new_text() {
        let (mut provider, mut snapshot) = busy();
        let held = queue(&mut provider, &mut snapshot, "use rebase");
        let mut out = ProviderOutput::default();
        provider.hold_queued(&held, &mut out).unwrap();

        let edit = QueuedEdit {
            text: Some("use merge".into()),
            steer: false,
        };
        let released = release(&mut provider, &mut snapshot, &held, edit);
        assert!(released.writes.is_empty());
        let item = snapshot.item(&held).unwrap();
        assert_eq!(
            (item.text.as_str(), item.status.as_deref()),
            ("use merge", Some(QUEUED))
        );
        let next = feed(&mut provider, &mut snapshot, turn_completed());
        assert_eq!(
            request(&next, "turn/start")["params"]["input"][0]["text"],
            "use merge"
        );
    }

    #[test]
    fn a_queued_message_shows_its_images_and_keeps_them_when_edited() {
        let (mut provider, mut snapshot) = busy();
        let image = ChatImage {
            media_type: "image/png".into(),
            data: "aGk=".into(),
        };
        let mut out = ProviderOutput::default();
        provider.send("look", &[image], &mut out).unwrap();
        for event in &out.events {
            snapshot.apply(event);
        }
        let queued = snapshot.items.last().unwrap().clone();
        assert_eq!(queued.text, "look");
        assert_eq!(queued.images.len(), 1);
        assert!(Path::new(&queued.images[0]).starts_with(sent_images::root()));

        provider.hold_queued(&queued.id, &mut out).unwrap();
        let edit = QueuedEdit {
            text: Some("look again".into()),
            steer: false,
        };
        release(&mut provider, &mut snapshot, &queued.id, edit);
        let edited = snapshot.item(&queued.id).unwrap();
        assert_eq!(edited.text, "look again");
        assert_eq!(edited.images, queued.images);
    }

    #[test]
    fn releasing_an_edited_message_to_steer_sends_its_new_text_into_the_turn() {
        let (mut provider, mut snapshot) = busy();
        let held = queue(&mut provider, &mut snapshot, "use rebase");
        let mut out = ProviderOutput::default();
        provider.hold_queued(&held, &mut out).unwrap();

        let edit = QueuedEdit {
            text: Some("use merge".into()),
            steer: true,
        };
        let released = release(&mut provider, &mut snapshot, &held, edit);
        assert_eq!(
            request(&released, "turn/steer")["params"]["input"][0]["text"],
            "use merge"
        );
        assert!(snapshot.item(&held).is_none());
    }

    #[test]
    fn steering_an_edit_before_the_turn_starts_leaves_the_message_held_and_unchanged() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider.send("go", &[], &mut out).unwrap();
        let held = queue(&mut provider, &mut snapshot, "use rebase");
        provider.hold_queued(&held, &mut out).unwrap();

        let edit = QueuedEdit {
            text: Some("use merge".into()),
            steer: true,
        };
        let mut failed = ProviderOutput::default();
        let result = provider.release_queued(&held, &edit, &mut failed);
        assert_eq!(result, Err(STARTING_TURN.into()));
        let queued = &provider.queued[0];
        assert_eq!((queued.text.as_str(), queued.held), ("use rebase", true));
    }

    #[test]
    fn a_queued_compaction_cannot_be_held() {
        let (mut provider, mut snapshot) = busy();
        let compact = compacted_mid_turn(&mut provider, &mut snapshot);
        let mut out = ProviderOutput::default();
        assert!(provider.hold_queued(&compact, &mut out).is_err());
        assert!(provider.hold_queued("missing", &mut out).is_err());
    }

    fn compacted_mid_turn(provider: &mut CodexProvider, snapshot: &mut ChatSnapshot) -> String {
        let mut out = ProviderOutput::default();
        provider.compact(None, &mut out).unwrap();
        assert!(out.writes.is_empty());
        for event in &out.events {
            snapshot.apply(event);
        }
        let item = snapshot.items.last().unwrap();
        assert_eq!(
            (item.text.as_str(), item.status.as_deref()),
            ("/compact", Some(QUEUED))
        );
        item.id.clone()
    }

    #[test]
    fn compaction_asked_mid_turn_waits_for_the_turn_with_the_messages_behind_it() {
        let (mut provider, mut snapshot) = busy();
        let compact = compacted_mid_turn(&mut provider, &mut snapshot);
        queue(&mut provider, &mut snapshot, "then continue");

        let compaction = feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1", "status": "completed" } } }),
        );
        assert_eq!(
            request(&compaction, "thread/compact/start")["params"]["threadId"],
            "th1"
        );
        assert!(compaction
            .events
            .contains(&ChatEvent::Remove { id: compact }));
        assert!(!compaction
            .writes
            .iter()
            .any(|line| line.contains("turn/start") || line.contains("turn/interrupt")));
        assert_eq!(snapshot.status, ChatStatus::Busy);
        let mut out = ProviderOutput::default();
        provider.send("meanwhile", &[], &mut out).unwrap();
        assert!(out.writes.is_empty());

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/started", "params": { "threadId": "th1", "turn": { "id": "t2" } } }),
        );
        let next = feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t2", "status": "completed" } } }),
        );
        assert_eq!(
            request(&next, "turn/start")["params"]["input"][0]["text"],
            "then continue"
        );
    }

    #[test]
    fn steering_a_queued_compaction_compacts_now() {
        let (mut provider, mut snapshot) = busy();
        let compact = compacted_mid_turn(&mut provider, &mut snapshot);
        let mut out = ProviderOutput::default();
        provider.steer_queued(&compact, &mut out).unwrap();
        assert_eq!(
            request(&out, "thread/compact/start")["params"]["threadId"],
            "th1"
        );
        assert!(out.events.contains(&ChatEvent::Remove { id: compact }));
        let end = feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1", "status": "interrupted" } } }),
        );
        assert!(end.writes.is_empty());
    }

    fn rejection(out: &ProviderOutput, method: &str) -> Value {
        json!({ "id": request(out, method)["id"], "error": { "code": -32600, "message": "not now" } })
    }

    #[test]
    fn a_rejected_compaction_shows_the_error_and_leaves_the_chat_ready() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider.compact(None, &mut out).unwrap();
        feed(
            &mut provider,
            &mut snapshot,
            rejection(&out, "thread/compact/start"),
        );
        assert_eq!(snapshot.status, ChatStatus::Idle);
        let error = snapshot.items.last().unwrap();
        assert_eq!(
            (&error.kind, error.text.as_str()),
            (
                &ItemKind::Error,
                "Codex did not compact the conversation: not now"
            )
        );
        let mut out = ProviderOutput::default();
        provider.send("go on", &[], &mut out).unwrap();
        request(&out, "turn/start");
    }

    #[test]
    fn a_rejected_compaction_runs_the_message_queued_behind_it() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider.compact(None, &mut out).unwrap();
        queue(&mut provider, &mut snapshot, "then continue");
        let next = feed(
            &mut provider,
            &mut snapshot,
            rejection(&out, "thread/compact/start"),
        );
        assert_eq!(
            request(&next, "turn/start")["params"]["input"][0]["text"],
            "then continue"
        );
        assert_eq!(snapshot.status, ChatStatus::Busy);
    }

    #[test]
    fn a_compaction_rejected_mid_turn_leaves_the_turn_running() {
        let (mut provider, mut snapshot) = busy();
        let compact = compacted_mid_turn(&mut provider, &mut snapshot);
        queue(&mut provider, &mut snapshot, "then continue");
        let mut out = ProviderOutput::default();
        provider.steer_queued(&compact, &mut out).unwrap();
        let rejected = feed(
            &mut provider,
            &mut snapshot,
            rejection(&out, "thread/compact/start"),
        );
        assert!(rejected.writes.is_empty() && !rejected.completes_turn);
        assert_eq!(snapshot.items.last().unwrap().kind, ItemKind::Error);
        let mut out = ProviderOutput::default();
        provider.interrupt(&mut out);
        assert_eq!(request(&out, "turn/interrupt")["params"]["turnId"], "t1");
    }

    #[test]
    fn a_rejected_turn_runs_the_next_queued_message() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider.send("go", &[], &mut out).unwrap();
        queue(&mut provider, &mut snapshot, "use rebase");
        let next = feed(&mut provider, &mut snapshot, rejection(&out, "turn/start"));
        assert!(next.completes_turn && next.starts_turn);
        assert_eq!(
            request(&next, "turn/start")["params"]["input"][0]["text"],
            "use rebase"
        );
        assert_eq!(snapshot.items.last().unwrap().text, "not now");
        assert_eq!(snapshot.status, ChatStatus::Busy);
    }

    #[test]
    fn a_rejected_queued_message_keeps_its_text_in_the_error() {
        let (mut provider, mut snapshot) = busy();
        queue(&mut provider, &mut snapshot, "use rebase");
        let next = feed(&mut provider, &mut snapshot, turn_completed());
        feed(&mut provider, &mut snapshot, rejection(&next, "turn/start"));
        assert_eq!(
            snapshot.items.last().unwrap().text,
            "not now\n\nMessage not sent: use rebase"
        );
        assert_eq!(snapshot.status, ChatStatus::Idle);
    }

    #[test]
    fn an_unsent_message_is_described_with_its_image_count() {
        assert_eq!(message_with_image_count("look", 0), "look");
        assert_eq!(message_with_image_count("", 1), "(1 image)");
        assert_eq!(message_with_image_count("look", 2), "look (2 images)");
    }

    #[test]
    fn a_rejected_message_leaves_its_commands_for_the_next() {
        let (mut provider, mut snapshot) = resumed();
        provider.add_context(shell_context("ls"));
        let mut out = ProviderOutput::default();
        provider.send("go", &[], &mut out).unwrap();
        assert!(provider.context.is_empty());
        feed(&mut provider, &mut snapshot, rejection(&out, "turn/start"));
        assert_eq!(provider.context, [shell_context("ls")]);
    }

    #[test]
    fn steering_a_queued_message_sends_it_into_the_turn_and_marks_its_echo() {
        let (mut provider, mut snapshot) = busy();
        let queued = queue(&mut provider, &mut snapshot, "use rebase");
        let mut out = ProviderOutput::default();
        provider.steer_queued(&queued, &mut out).unwrap();
        assert_eq!(
            request(&out, "turn/steer")["params"]["input"][0]["text"],
            "use rebase"
        );
        assert!(out
            .events
            .contains(&ChatEvent::Remove { id: queued.clone() }));
        assert!(provider.steer_queued(&queued, &mut out).is_err());

        feed(
            &mut provider,
            &mut snapshot,
            user_echo("item/started", "u2", "use rebase"),
        );
        feed(
            &mut provider,
            &mut snapshot,
            user_echo("item/completed", "u2", "use rebase"),
        );
        assert_eq!(
            snapshot.item("u2").unwrap().status.as_deref(),
            Some(STEERED)
        );
        feed(
            &mut provider,
            &mut snapshot,
            user_echo("item/started", "u3", "plain"),
        );
        assert_eq!(snapshot.item("u3").unwrap().status, None);
    }

    #[test]
    fn a_rejected_steer_is_reported_and_marks_nothing() {
        let (mut provider, mut snapshot) = busy();
        let mut out = ProviderOutput::default();
        provider.steer("use rebase", &mut out).unwrap();
        let id = request(&out, "turn/steer")["id"].clone();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": id, "error": { "code": -32600, "message": "no active turn" } }),
        );
        assert_eq!(
            snapshot.items.last().unwrap().text,
            "Codex did not take the message: no active turn"
        );
        feed(
            &mut provider,
            &mut snapshot,
            user_echo("item/started", "u2", "next"),
        );
        assert_eq!(snapshot.item("u2").unwrap().status, None);
    }

    #[test]
    fn steering_an_idle_thread_starts_a_turn() {
        let (mut provider, _) = resumed();
        let mut out = ProviderOutput::default();
        provider.steer("use rebase", &mut out).unwrap();
        assert!(out.starts_turn);
        assert_eq!(
            request(&out, "turn/start")["params"]["input"][0]["text"],
            "use rebase"
        );
    }

    #[test]
    fn history_marks_interrupted_turns() {
        let items = thread_items(&json!({ "turns": [
            { "id": "t1", "status": "interrupted", "items": [
                { "type": "userMessage", "id": "u1", "content": [{ "type": "text", "text": "go" }] },
            ] },
            { "id": "t2", "status": "completed", "items": [] },
        ] }));
        let ids: Vec<_> = items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["u1", "interrupted-t1"]);
    }

    #[test]
    fn file_approval_shows_the_diff_and_replies_with_the_decision() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "item/started", "params": { "threadId": "th1", "item": {
                "type": "fileChange", "id": "f1", "status": "inProgress",
                "changes": [{ "path": "/wt/a/x.txt", "kind": { "type": "add" }, "diff": "+hi\n" }],
            } } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 0, "method": "item/fileChange/requestApproval", "params": { "threadId": "th1", "turnId": "t1", "itemId": "f1" } }),
        );
        let pending = &snapshot.pending[0];
        assert_eq!(pending.id, "0");
        assert!(matches!(
            pending.kind,
            PendingKind::Approval {
                feedback: false,
                editable_plan: false,
                ..
            }
        ));
        assert!(pending.detail.as_deref().unwrap().contains("+hi"));

        let mut out = ProviderOutput::default();
        let response = ChatResponse {
            decision: Some("decline".into()),
            ..Default::default()
        };
        provider
            .respond("0", &response, &snapshot, &mut out)
            .unwrap();
        assert_eq!(
            written(&out)[0],
            json!({ "id": 0, "result": { "decision": "decline" } })
        );
        for event in &out.events {
            snapshot.apply(event);
        }
        assert!(snapshot.pending.is_empty());
        assert!(provider
            .respond("0", &response, &snapshot, &mut ProviderOutput::default())
            .is_err());
    }

    #[test]
    fn async_questions_become_pending_and_are_answered_with_the_reply_envelope() {
        let (mut provider, mut snapshot) = resumed();
        let question = json!({ "method": "item/completed", "params": { "threadId": "th1", "item": {
            "type": "agentMessage", "id": "call_1", "text": "Qué prefieres?\n- Café\n- Té",
            "delivery": "async", "questions": [{ "title": "Qué prefieres?", "options": ["Café", "Té"] }],
        } } });
        feed(&mut provider, &mut snapshot, question.clone());
        feed(&mut provider, &mut snapshot, question);
        assert_eq!(snapshot.pending.len(), 1);
        let PendingKind::Question { questions } = &snapshot.pending[0].kind else {
            panic!("expected a question");
        };
        let labels: Vec<_> = questions[0]
            .options
            .iter()
            .map(|o| o.label.as_str())
            .collect();
        assert_eq!(labels, ["Café", "Té"]);
        assert!(questions[0].allow_other);
        let question_id = questions[0].id.clone();
        assert_eq!(question_id, r#"["request_user_input_async","call_1",0]"#);

        let mut out = ProviderOutput::default();
        let answers = ChatResponse {
            decision: None,
            answers: HashMap::from([(question_id.clone(), vec!["Té".to_string()])]),
            ..Default::default()
        };
        provider
            .respond("async:call_1", &answers, &snapshot, &mut out)
            .unwrap();
        let writes = written(&out);
        assert_eq!(writes[0]["method"], "turn/start");
        let reply = writes[0]["params"]["input"][0]["text"].as_str().unwrap();
        let body = reply
            .strip_prefix("<send_user_message_question_reply>\n")
            .and_then(|rest| rest.strip_suffix("\n</send_user_message_question_reply>"))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            json!([{ "answer": "Té", "question": "Qué prefieres?", "questionItemId": question_id }])
        );
        assert!(out
            .events
            .iter()
            .any(|e| matches!(e, ChatEvent::Resolved { id } if id == "async:call_1")));
        assert_eq!(
            reply_display_text(reply).as_deref(),
            Some("> Qué prefieres?\n\nTé")
        );
    }

    #[test]
    fn a_new_message_supersedes_unanswered_async_questions() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "item/completed", "params": { "threadId": "th1", "item": {
                "type": "agentMessage", "id": "call_2", "text": "?", "questions": [{ "title": "Name?", "options": null }],
            } } }),
        );
        assert_eq!(snapshot.pending.len(), 1);
        let mut out = ProviderOutput::default();
        provider.send("never mind", &[], &mut out).unwrap();
        for event in &out.events {
            snapshot.apply(event);
        }
        assert!(snapshot.pending.is_empty());
    }

    #[test]
    fn questions_and_unsupported_requests_get_explicit_replies() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": "q", "method": "item/tool/requestUserInput", "params": { "threadId": "th1", "itemId": "call_q", "questions": [
                { "id": "color", "header": "Color", "question": "Pick one", "isOther": true, "isSecret": false,
                  "options": [{ "label": "Red", "description": "warm" }] },
            ] } }),
        );
        let asked = snapshot.item("call_q").unwrap();
        assert_eq!(asked.kind, ItemKind::Question);
        assert_eq!(asked.status.as_deref(), Some("inProgress"));
        assert_eq!(asked.questions[0].header, "Color");
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 9, "method": "item/unsupported/request", "params": { "threadId": "th1" } }),
        );
        assert!(
            matches!(&snapshot.pending[0].kind, PendingKind::Question { questions } if questions[0].allow_other)
        );
        assert_eq!(snapshot.pending[1].kind, PendingKind::Unsupported);

        let mut out = ProviderOutput::default();
        let answers = ChatResponse {
            decision: None,
            answers: HashMap::from([("color".to_string(), vec!["Red".to_string()])]),
            ..Default::default()
        };
        provider
            .respond("q", &answers, &snapshot, &mut out)
            .unwrap();
        provider
            .respond("9", &ChatResponse::default(), &snapshot, &mut out)
            .unwrap();
        let writes = written(&out);
        assert_eq!(
            writes[0]["result"]["answers"]["color"]["answers"],
            json!(["Red"])
        );
        assert_eq!(writes[1]["error"]["code"], UNSUPPORTED);
        assert_eq!(out.kept, ["call_q"]);
        for event in &out.events {
            snapshot.apply(event);
        }
        let answered = snapshot.item("call_q").unwrap();
        assert_eq!(answered.status.as_deref(), Some("completed"));
        assert_eq!(answered.questions[0].answer.as_deref(), Some("Red"));
    }

    #[test]
    fn answering_a_question_missing_from_the_chat_keeps_nothing() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": "q", "method": "item/tool/requestUserInput", "params": { "threadId": "th1", "itemId": "call_q", "questions": [
                { "id": "color", "header": "Color", "question": "Pick one", "options": [] },
            ] } }),
        );
        let mut out = ProviderOutput::default();
        provider
            .respond(
                "q",
                &ChatResponse::default(),
                &ChatSnapshot::new(0),
                &mut out,
            )
            .unwrap();
        assert!(out.kept.is_empty());
    }

    #[test]
    fn question_items_hide_secret_answers_and_stop_when_resolved_elsewhere() {
        let (mut provider, mut snapshot) = resumed();
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": "q", "method": "item/tool/requestUserInput", "params": { "threadId": "th1", "itemId": "call_q", "questions": [
                { "id": "token", "header": "Token", "question": "Paste it", "isSecret": true, "options": [] },
                { "id": "name", "header": "Name", "question": "Who?", "isOther": true, "options": [] },
            ] } }),
        );
        assert_eq!(out.kept, ["call_q"]);
        let mut out = ProviderOutput::default();
        let response = ChatResponse {
            answers: HashMap::from([("token".to_string(), vec!["s3cr3t".to_string()])]),
            ..Default::default()
        };
        provider
            .respond("q", &response, &snapshot, &mut out)
            .unwrap();
        for event in &out.events {
            snapshot.apply(event);
        }
        let answered = snapshot.item("call_q").unwrap();
        assert_eq!(answered.questions[0].answer.as_deref(), Some(SECRET_ANSWER));
        assert_eq!(answered.questions[1].answer, None);

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": "r", "method": "item/tool/requestUserInput", "params": { "threadId": "th1", "questions": [
                { "id": "color", "header": "Color", "question": "Pick one", "options": [] },
            ] } }),
        );
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "serverRequest/resolved", "params": { "threadId": "th1", "requestId": "r" } }),
        );
        assert_eq!(out.kept.len(), 1);
        assert!(out.kept[0].starts_with("question-"));
        assert_eq!(
            snapshot.item(&out.kept[0]).unwrap().status.as_deref(),
            Some("stopped")
        );
        assert!(snapshot.pending.is_empty());
    }

    #[test]
    fn resolved_notification_clears_a_request_answered_elsewhere() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 5, "method": "item/commandExecution/requestApproval", "params": { "threadId": "th1", "command": "ls", "cwd": "/wt/a" } }),
        );
        assert!(snapshot.pending[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("$ ls"));
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "serverRequest/resolved", "params": { "threadId": "th1", "requestId": 5 } }),
        );
        assert!(snapshot.pending.is_empty());
    }

    #[test]
    fn uses_config_model_and_effort_without_a_remembered_selection() {
        let (mut provider, _) = ready(None);
        provider.adopt_config(&json!({ "config": {
            "model": "configured", "model_reasoning_effort": "low"
        } }));
        assert_eq!(provider.controls.model.as_deref(), Some("configured"));
        assert_eq!(provider.controls.effort.as_deref(), Some("low"));
    }

    #[test]
    fn remembered_selection_overrides_config_and_is_sent_on_the_first_turn() {
        for resume in [None, Some("th1")] {
            for config_first in [true, false] {
                let (mut provider, mut snapshot) = ready(resume);
                provider.restore_selection(super::super::preferences::ModelSelection {
                    model: Some("economical".into()),
                    effort: Some("low".into()),
                });
                feed(
                    &mut provider,
                    &mut snapshot,
                    json!({ "id": 2, "result": { "account": {} } }),
                );
                let config = json!({ "id": 4, "result": { "config": {
                    "model": "expensive", "model_reasoning_effort": "high"
                } } });
                let models = json!({ "id": 3, "result": { "data": [
                    { "id": "expensive", "isDefault": true },
                    { "id": "economical", "supportedReasoningEfforts": [{ "reasoningEffort": "low" }] }
                ] } });
                let responses = if config_first {
                    [config, models]
                } else {
                    [models, config]
                };
                for response in responses {
                    feed(&mut provider, &mut snapshot, response);
                }
                feed(
                    &mut provider,
                    &mut snapshot,
                    json!({ "id": THREAD_CALL, "result": {
                    "thread": { "id": "th1", "turns": [] }
                } }),
                );
                assert_eq!(snapshot.controls.model.as_deref(), Some("economical"));
                assert_eq!(snapshot.controls.effort.as_deref(), Some("low"));
                let mut out = ProviderOutput::default();
                provider.send("go", &[], &mut out).unwrap();
                let turn = request(&out, "turn/start");
                assert_eq!(turn["params"]["model"], "economical");
                assert_eq!(turn["params"]["effort"], "low");
            }
        }
    }

    fn requiring(model: Option<&str>, effort: Option<&str>) -> (Option<String>, Option<String>) {
        let selection =
            |model: Option<&str>, effort: Option<&str>| super::super::preferences::ModelSelection {
                model: model.map(String::from),
                effort: effort.map(String::from),
            };
        let (mut provider, _) = ready(None);
        provider.restore_selection(selection(Some("expensive"), Some("high")));
        provider.require_selection(selection(model, effort));
        provider.adopt_config(&json!({ "config": { "model": "configured" } }));
        provider.adopt_models(&json!({ "data": [
            { "id": "economical", "supportedReasoningEfforts": [{ "reasoningEffort": "low" }] },
            { "id": "expensive", "supportedReasoningEfforts": [{ "reasoningEffort": "high" }] },
        ] }));
        (provider.controls.model, provider.controls.effort)
    }

    #[test]
    fn a_required_effort_alone_keeps_the_model_of_the_config() {
        let (mut provider, _) = ready(None);
        provider.require_selection(super::super::preferences::ModelSelection {
            model: None,
            effort: Some("high".into()),
        });
        provider.adopt_config(
            &json!({ "config": { "model": "configured", "model_reasoning_effort": "low" } }),
        );
        assert_eq!(provider.controls.model.as_deref(), Some("configured"));
        assert_eq!(provider.controls.effort.as_deref(), Some("high"));
    }

    #[test]
    fn a_required_selection_replaces_the_remembered_one_where_it_says() {
        let named = |model: &str, effort: &str| (Some(model.into()), Some(effort.into()));
        assert_eq!(
            requiring(Some("economical"), Some("low")),
            named("economical", "low")
        );
        assert_eq!(requiring(None, Some("low")), named("expensive", "low"));
        assert_eq!(
            requiring(Some("economical"), None),
            (Some("economical".into()), None)
        );
    }

    #[test]
    fn changing_model_does_not_restore_an_incompatible_effort_from_config() {
        let (mut provider, _) = resumed();
        provider.adopt_models(&json!({ "data": [
            { "id": "economical", "supportedReasoningEfforts": [{ "reasoningEffort": "low" }] }
        ] }));
        provider.controls.effort = Some("high".into());
        provider
            .configure(
                &ChatSetting::Model("economical".into()),
                &mut ProviderOutput::default(),
            )
            .unwrap();
        provider.adopt_config(
            &json!({ "config": { "model": "expensive", "model_reasoning_effort": "high" } }),
        );
        assert_eq!(provider.controls.model.as_deref(), Some("economical"));
        assert_eq!(provider.controls.effort, None);
        let saved = super::super::preferences::ModelSelection {
            model: provider.controls.model.clone(),
            effort: None,
        };
        let (mut restored, _) = ready(None);
        restored.restore_selection(saved);
        restored.adopt_config(&json!({ "config": { "model_reasoning_effort": "high" } }));
        assert_eq!(restored.controls.effort, None);
        assert_eq!(restored.controls.model.as_deref(), Some("economical"));
    }

    #[test]
    fn composer_choices_are_sent_with_every_turn() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 3, "result": { "data": [
                { "id": "fast", "displayName": "Fast", "hidden": false, "isDefault": true,
                  "supportedReasoningEfforts": [{ "reasoningEffort": "low" }, { "reasoningEffort": "high" }] },
                { "id": "secret", "hidden": true, "supportedReasoningEfforts": [] },
            ] } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 4, "result": { "config": { "model_reasoning_effort": "high", "approvals_reviewer": "auto_review" } } }),
        );
        let controls = &snapshot.controls;
        assert_eq!(controls.models.len(), 1);
        assert_eq!(controls.model.as_deref(), Some("fast"));
        assert_eq!(controls.effort.as_deref(), Some("high"));

        let mut out = ProviderOutput::default();
        provider.send("go", &[], &mut out).unwrap();
        let turn = request(&out, "turn/start")["params"].clone();
        assert_eq!(turn["model"], "fast");
        assert_eq!(turn["effort"], "high");
        assert_eq!(turn["approvalsReviewer"], "auto_review");
        assert_eq!(turn["collaborationMode"]["mode"], "default");
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1" } } }),
        );

        let mut out = ProviderOutput::default();
        provider
            .configure(&ChatSetting::Mode("ask".into()), &mut out)
            .unwrap();
        provider
            .configure(&ChatSetting::Effort("low".into()), &mut out)
            .unwrap();
        assert!(provider
            .configure(&ChatSetting::Mode("yolo".into()), &mut out)
            .is_err());
        provider
            .configure(&ChatSetting::Mode("plan".into()), &mut out)
            .unwrap();
        provider.send("plan it", &[], &mut out).unwrap();
        let turn = request(&out, "turn/start")["params"].clone();
        assert_eq!(turn["effort"], "low");
        assert_eq!(turn["collaborationMode"]["mode"], "plan");
        assert_eq!(
            turn["collaborationMode"]["settings"]["reasoning_effort"],
            "low"
        );
    }

    #[test]
    fn read_only_sessions_send_their_sandbox_and_schema_with_every_turn() {
        let (provider, _) = resumed();
        let schema = json!({ "type": "object" });
        let mut provider = provider
            .fixed_approval("never")
            .read_only()
            .output_schema(schema.clone());
        let mut out = ProviderOutput::default();
        provider.send("review", &[], &mut out).unwrap();
        let params = &request(&out, "turn/start")["params"];
        assert_eq!(params["sandboxPolicy"], json!({ "type": "readOnly" }));
        assert_eq!(params["outputSchema"], schema);
    }

    #[test]
    fn a_fixed_approval_holds_every_turn_inside_the_workspace() {
        let (provider, mut snapshot) = resumed();
        let mut provider = provider.fixed_approval("never");
        for mode in ["full", "ask", "default"] {
            let mut out = ProviderOutput::default();
            provider
                .configure(&ChatSetting::Mode(mode.into()), &mut out)
                .unwrap();
            provider.send("go", &[], &mut out).unwrap();
            let params = &request(&out, "turn/start")["params"];
            assert_eq!(params["approvalPolicy"], "never", "{mode}");
            assert_eq!(params["approvalsReviewer"], "user", "{mode}");
            assert_eq!(
                params["sandboxPolicy"],
                json!({ "type": "workspaceWrite", "writableRoots": ["/wt/b"] }),
                "{mode}"
            );
            feed(
                &mut provider,
                &mut snapshot,
                json!({
                    "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1" } }
                }),
            );
        }
    }

    #[test]
    fn unanswered_approvals_resolve_with_the_unattended_default() {
        let (mut provider, mut snapshot) = resumed();
        for (id, default, decision) in [
            (5, PendingDefault::Deny, "decline"),
            (6, PendingDefault::Allow, "accept"),
        ] {
            feed(
                &mut provider,
                &mut snapshot,
                json!({ "id": id, "method": "item/commandExecution/requestApproval", "params": { "threadId": "th1", "command": "ls", "cwd": "/wt/a" } }),
            );
            let mut out = ProviderOutput::default();
            let response = provider.unattended_response(default);
            provider
                .respond(&id.to_string(), &response, &snapshot, &mut out)
                .unwrap();
            assert_eq!(
                written(&out),
                [json!({ "id": id, "result": { "decision": decision } })]
            );
        }
    }

    #[test]
    fn permission_modes_override_and_restore_the_sandbox_on_each_turn() {
        let (mut provider, mut snapshot) = resumed();
        assert_eq!(provider.controls.mode.as_deref(), Some("auto"));
        let configured_sandbox = json!({ "type": "readOnly", "networkAccess": false });
        provider.config_sandbox = Some(configured_sandbox.clone());
        provider.adopt_config(&json!({ "config": {
            "approval_policy": "untrusted", "approvals_reviewer": "user"
        }}));
        for (mode, approval, reviewer, sandbox) in [
            (
                "auto",
                "on-request",
                "auto_review",
                json!({ "type": "workspaceWrite", "writableRoots": ["/wt/b"] }),
            ),
            (
                "full",
                "never",
                "user",
                json!({ "type": "dangerFullAccess" }),
            ),
            (
                "ask",
                "on-request",
                "user",
                json!({ "type": "workspaceWrite", "writableRoots": ["/wt/b"] }),
            ),
            (
                "full",
                "never",
                "user",
                json!({ "type": "dangerFullAccess" }),
            ),
            ("default", "untrusted", "user", configured_sandbox),
            (
                "plan",
                "on-request",
                "auto_review",
                json!({ "type": "workspaceWrite", "writableRoots": ["/wt/b"] }),
            ),
        ] {
            let mut out = ProviderOutput::default();
            provider
                .configure(&ChatSetting::Mode(mode.into()), &mut out)
                .unwrap();
            provider.send("go", &[], &mut out).unwrap();
            let params = &request(&out, "turn/start")["params"];
            assert_eq!(params["approvalPolicy"], approval, "{mode}");
            assert_eq!(params["approvalsReviewer"], reviewer, "{mode}");
            assert_eq!(params["sandboxPolicy"], sandbox, "{mode}");
            feed(
                &mut provider,
                &mut snapshot,
                json!({
                    "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1" } }
                }),
            );
        }
    }

    #[test]
    fn skills_become_commands_and_skill_inputs() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 6, "result": { "data": [{ "cwd": "/wt/a", "errors": [], "skills": [
                { "name": "deploy", "description": "Ship it", "path": "/s/deploy/SKILL.md", "enabled": true },
                { "name": "off", "description": "", "path": "/s/off/SKILL.md", "enabled": false },
            ] }] } }),
        );
        let names: Vec<_> = snapshot
            .controls
            .commands
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert!(names.contains(&"model") && names.contains(&"deploy") && !names.contains(&"off"));
        let deploy = snapshot
            .controls
            .commands
            .iter()
            .find(|c| c.name == "deploy")
            .unwrap();
        assert_eq!(
            deploy.action,
            CommandAction::Insert {
                text: "$deploy ".into()
            }
        );

        let mut out = ProviderOutput::default();
        provider.send("$deploy now", &[], &mut out).unwrap();
        let input = &request(&out, "turn/start")["params"]["input"];
        assert_eq!(
            input[1],
            json!({ "type": "skill", "name": "deploy", "path": "/s/deploy/SKILL.md" })
        );
    }

    #[test]
    fn plan_and_token_usage_update_the_controls() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/plan/updated", "params": { "threadId": "th1", "turnId": "t1", "explanation": null, "plan": [
                { "step": "Read code", "status": "completed" }, { "step": "Edit", "status": "inProgress" },
            ] } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "thread/tokenUsage/updated", "params": { "threadId": "th1", "turnId": "t1", "tokenUsage": {
                "total": { "totalTokens": 900 }, "last": { "totalTokens": 400 }, "modelContextWindow": 1000,
            } } }),
        );
        assert_eq!(snapshot.controls.todos[1].status, "inProgress");
        assert_eq!(
            snapshot.controls.context,
            Some(ContextUsage {
                used: 400,
                max: 1000
            })
        );
        let mut out = ProviderOutput::default();
        assert!(provider.compact(Some("keep notes"), &mut out).is_err());
        assert!(out.writes.is_empty());
        let mut out = ProviderOutput::default();
        provider.compact(None, &mut out).unwrap();
        assert_eq!(
            request(&out, "thread/compact/start")["params"]["threadId"],
            "th1"
        );
    }

    #[test]
    fn review_starts_inline_and_renders_the_result_as_its_own_item() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider
            .review(
                &ReviewTarget::BaseBranch {
                    branch: "main".into(),
                },
                &mut out,
            )
            .unwrap();
        assert_eq!(
            request(&out, "review/start")["params"],
            json!({ "threadId": "th1", "target": { "type": "baseBranch", "branch": "main" }, "delivery": "inline" })
        );
        assert!(provider
            .review(&ReviewTarget::UncommittedChanges, &mut out)
            .is_err());
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "item/completed", "params": { "threadId": "th1", "item": {
                "type": "exitedReviewMode", "id": "r1", "review": "No issues found.",
            } } }),
        );
        let review = snapshot.items.iter().find(|i| i.id == "r1").unwrap();
        assert_eq!(review.kind, ItemKind::Review);
        assert_eq!(review.text, "No issues found.");
    }

    #[test]
    fn a_failed_review_returns_to_idle_and_explains_old_codex_versions() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider
            .review(&ReviewTarget::UncommittedChanges, &mut out)
            .unwrap();
        let id = request(&out, "review/start")["id"].clone();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": id, "error": { "code": UNSUPPORTED, "message": "method not found" } }),
        );
        assert_eq!(snapshot.status, ChatStatus::Idle);
        let error = snapshot
            .items
            .iter()
            .rfind(|i| i.kind == ItemKind::Error)
            .unwrap();
        assert_eq!(error.text, REVIEW_UNSUPPORTED);
        assert!(provider
            .review(&ReviewTarget::UncommittedChanges, &mut out)
            .is_ok());
    }

    #[test]
    fn always_allow_sends_the_proposed_exec_policy_amendment() {
        let (mut provider, mut snapshot) = resumed();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": 7, "method": "item/commandExecution/requestApproval", "params": {
                "threadId": "th1", "command": "cargo test --lib", "proposedExecpolicyAmendment": ["cargo", "test"],
            } }),
        );
        let PendingKind::Approval { decisions, .. } = &snapshot.pending[0].kind else {
            panic!("expected approval");
        };
        assert!(decisions
            .iter()
            .any(|d| d.label == "Always allow `cargo test`"));
        let mut out = ProviderOutput::default();
        let always = ChatResponse {
            decision: Some(ALWAYS_ALLOW_COMMAND.into()),
            ..Default::default()
        };
        provider.respond("7", &always, &snapshot, &mut out).unwrap();
        assert_eq!(
            written(&out)[0]["result"]["decision"],
            json!({ "acceptWithExecpolicyAmendment": { "execpolicy_amendment": ["cargo", "test"] } })
        );
    }

    #[test]
    fn status_reads_rate_limits_and_merges_sparse_updates() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider.refresh_usage(&mut out).unwrap();
        let id = request(&out, "account/rateLimits/read")["id"].clone();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": id, "result": { "rateLimits": {
                "planType": "plus",
                "primary": { "usedPercent": 12, "windowDurationMins": 300, "resetsAt": 1_790_000_000 },
                "secondary": { "usedPercent": 44, "windowDurationMins": 10080, "resetsAt": 1_791_000_000 },
            } } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "account/rateLimits/updated", "params": { "rateLimits": {
                "planType": null, "primary": { "usedPercent": 30, "windowDurationMins": 300, "resetsAt": 1_790_000_000 }, "secondary": null,
            } } }),
        );
        let usage = snapshot.controls.usage.clone().unwrap();
        assert!(usage.supported);
        assert_eq!(usage.plan.as_deref(), Some("plus"));
        let windows: Vec<_> = usage
            .windows
            .iter()
            .map(|w| (w.label.as_str(), w.used_percent))
            .collect();
        assert_eq!(windows, [("5-hour limit", 30.0), ("Weekly limit", 44.0)]);
    }

    #[test]
    fn a_turn_tells_whether_the_service_refused_it() {
        let blocked = |info: Value| {
            let (mut provider, mut snapshot) = resumed();
            let completed = json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": {
                "id": "t1", "status": "failed", "error": { "message": "Refused", "codexErrorInfo": info },
            } } });
            feed(&mut provider, &mut snapshot, completed).blocked
        };
        let limited = Some(BlockKind::UsageLimit);
        assert_eq!(blocked(json!("organizationSpendLimitExceeded")), limited);
        assert_eq!(
            blocked(json!({ "usageLimitExceeded": { "resetsAt": 1 } })),
            limited
        );
        assert_eq!(blocked(json!("unauthorized")), Some(BlockKind::SignedOut));
        assert_eq!(blocked(json!("serverOverloaded")), None);
        assert_eq!(blocked(Value::Null), None);
    }

    #[test]
    fn a_turn_the_usage_limit_stopped_ends_with_when_it_renews() {
        let (mut provider, mut snapshot) = resumed();
        let resets_at = |snapshot: &ChatSnapshot| snapshot.items.last().unwrap().limit_resets_at;
        let completed = |info: Value| {
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": {
            "id": "t1", "status": "failed", "error": { "message": "You've hit your usage limit", "codexErrorInfo": info },
        } } })
        };

        feed(
            &mut provider,
            &mut snapshot,
            completed(json!({ "usageLimitExceeded": { "resetsAt": 1_790_000_000 } })),
        );
        assert_eq!(resets_at(&snapshot), Some(1_790_000_000));

        feed(
            &mut provider,
            &mut snapshot,
            completed(json!("usageLimitExceeded")),
        );
        assert_eq!(resets_at(&snapshot), None);
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "account/rateLimits/updated", "params": { "rateLimits": {
                "primary": { "usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1_790_000_000 },
                "secondary": { "usedPercent": 100, "windowDurationMins": 10080, "resetsAt": 1_791_000_000 },
            } } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            completed(json!("usageLimitExceeded")),
        );
        assert_eq!(resets_at(&snapshot), Some(1_791_000_000));

        feed(
            &mut provider,
            &mut snapshot,
            completed(json!("serverOverloaded")),
        );
        assert_eq!(resets_at(&snapshot), None);

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "error", "params": { "threadId": "th1", "willRetry": false, "error": {
                "message": "You've hit your usage limit", "codexErrorInfo": "usageLimitExceeded",
            } } }),
        );
        assert_eq!(resets_at(&snapshot), Some(1_791_000_000));
    }

    fn retrying_error(info: Value) -> Value {
        json!({ "method": "error", "params": { "threadId": "th1", "turnId": "t1", "willRetry": true, "error": {
            "message": "Reconnecting... 2/5", "codexErrorInfo": info, "additionalDetails": "stream closed",
        } } })
    }

    #[test]
    fn a_retrying_error_shows_until_the_next_item_without_adding_items() {
        let (mut provider, mut snapshot) = busy();
        let items = snapshot.items.clone();
        let disconnected = json!({ "responseStreamDisconnected": { "httpStatusCode": null } });
        feed(&mut provider, &mut snapshot, retrying_error(disconnected));
        assert_eq!(snapshot.items, items);
        assert_eq!(
            snapshot.retry,
            Some(ApiRetry {
                attempt: None,
                max_retries: None,
                reason: Some("response stream disconnected".into()),
            })
        );
        let usage = json!({ "method": "thread/tokenUsage/updated", "params": { "threadId": "th1", "tokenUsage": {} } });
        feed(&mut provider, &mut snapshot, usage);
        assert!(snapshot.retry.is_some());
        let delta = json!({ "method": "item/agentMessage/delta", "params": { "threadId": "th1", "itemId": "a1", "delta": "Hi" } });
        let resumed = feed(&mut provider, &mut snapshot, delta.clone());
        assert_eq!(snapshot.retry, None);
        assert!(resumed.events.contains(&ChatEvent::Retry { retry: None }));
        let again = feed(&mut provider, &mut snapshot, delta);
        assert!(!again.events.contains(&ChatEvent::Retry { retry: None }));
    }

    #[test]
    fn a_retrying_error_names_simple_reasons_and_omits_other() {
        let (mut provider, mut snapshot) = busy();
        feed(
            &mut provider,
            &mut snapshot,
            retrying_error(json!("serverOverloaded")),
        );
        assert_eq!(
            snapshot.retry.as_ref().unwrap().reason.as_deref(),
            Some("server overloaded")
        );
        feed(&mut provider, &mut snapshot, retrying_error(json!("other")));
        assert_eq!(snapshot.retry.as_ref().unwrap().reason, None);
        feed(&mut provider, &mut snapshot, retrying_error(Value::Null));
        assert_eq!(snapshot.retry.as_ref().unwrap().reason, None);
    }

    #[test]
    fn a_retry_ends_with_the_turn() {
        let (mut provider, mut snapshot) = busy();
        feed(
            &mut provider,
            &mut snapshot,
            retrying_error(json!("serverOverloaded")),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": "t1", "status": "failed" } } }),
        );
        assert_eq!(snapshot.retry, None);
        let delta = json!({ "method": "item/agentMessage/delta", "params": { "threadId": "th1", "itemId": "a1", "delta": "Hi" } });
        let next = feed(&mut provider, &mut snapshot, delta);
        assert!(!next.events.contains(&ChatEvent::Retry { retry: None }));
    }

    #[test]
    fn status_is_unsupported_when_rate_limits_cannot_be_read() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider.refresh_usage(&mut out).unwrap();
        let id = request(&out, "account/rateLimits/read")["id"].clone();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": id, "error": { "code": -32601, "message": "unknown method" } }),
        );
        assert_eq!(snapshot.controls.usage.map(|u| u.supported), Some(false));
    }

    #[test]
    fn hooks_are_loaded_and_trusted_without_starting_a_model_turn() {
        let (mut provider, mut snapshot) = resumed();
        assert!(provider
            .controls
            .commands
            .iter()
            .any(|command| command.name == "hooks" && command.action == CommandAction::Hooks));
        let mut out = ProviderOutput::default();
        provider.configure(&ChatSetting::Hooks, &mut out).unwrap();
        let list = request(&out, "hooks/list");
        assert_eq!(list["params"], json!({"cwds":["/wt/a"]}));
        let loaded = feed(
            &mut provider,
            &mut snapshot,
            json!({"id":list["id"],"result":{"data":[{
                "cwd":"/wt/a", "errors":[], "warnings":[], "hooks":[{
                    "key":"hook-key", "currentHash":"sha256:reviewed", "eventName":"stop",
                    "sourcePath":"/user/hooks.json", "enabled":true, "isManaged":false,
                    "trustStatus":"untrusted", "handlerType":"command", "command":"wtm --cli agent event done --agent codex"
                }]
            }]}}),
        );
        assert!(loaded.writes.is_empty());
        assert!(!snapshot.controls.hooks.as_ref().unwrap().loading);
        let mut out = ProviderOutput::default();
        provider
            .configure(
                &ChatSetting::Hook(HookSetting {
                    key: "hook-key".into(),
                    hash: "sha256:reviewed".into(),
                    enabled: Some(true),
                    trust: true,
                }),
                &mut out,
            )
            .unwrap();
        let write = request(&out, "config/batchWrite");
        assert_eq!(write["params"]["reloadUserConfig"], true);
        let reloaded = feed(
            &mut provider,
            &mut snapshot,
            json!({"id":write["id"],"result":{}}),
        );
        request(&reloaded, "hooks/list");
        assert!(snapshot.controls.hooks.as_ref().unwrap().loading);
        assert!(!out.starts_turn && !reloaded.starts_turn);
        assert_eq!(snapshot.status, ChatStatus::Idle);

        let mut trusted =
            serde_json::to_value(&provider.controls.hooks.as_ref().unwrap().items[0]).unwrap();
        trusted["trustStatus"] = json!("trusted");
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "id": request(&reloaded, "hooks/list")["id"],
                "result": { "data": [{ "cwd": "/wt/a", "hooks": [trusted], "errors": [], "warnings": [] }] }
            }),
        );
        assert_eq!(
            snapshot.controls.hooks.as_ref().unwrap().items[0].trust_status,
            "trusted"
        );
        assert!(!snapshot.controls.hooks.as_ref().unwrap().loading);

        let mut out = ProviderOutput::default();
        provider
            .configure(
                &ChatSetting::Hook(HookSetting {
                    key: "hook-key".into(),
                    hash: "sha256:reviewed".into(),
                    enabled: Some(false),
                    trust: false,
                }),
                &mut out,
            )
            .unwrap();
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "id": request(&out, "config/batchWrite")["id"],
                "error": { "code": -32000, "message": "Permission denied" }
            }),
        );
        let hooks = snapshot.controls.hooks.as_ref().unwrap();
        assert_eq!(hooks.error.as_deref(), Some("Permission denied"));
        assert!(!hooks.loading);
        assert!(hooks.items[0].enabled);
    }

    #[test]
    fn hook_errors_are_visible_without_changing_conversation_status() {
        let (mut provider, mut snapshot) = resumed();
        for (code, message) in [(-32601, "unknown method"), (-32000, "Config is read-only")] {
            let mut out = ProviderOutput::default();
            provider.configure(&ChatSetting::Hooks, &mut out).unwrap();
            let list = request(&out, "hooks/list");
            feed(
                &mut provider,
                &mut snapshot,
                json!({"id":list["id"],"error":{"code":code,"message":message}}),
            );
            let hooks = snapshot.controls.hooks.as_ref().unwrap();
            assert!(!hooks.loading);
            assert!(hooks.error.as_deref().unwrap().contains(if code == -32601 {
                "update codex-cli"
            } else {
                message
            }));
            assert_eq!(snapshot.status, ChatStatus::Idle);
        }
        let mut out = ProviderOutput::default();
        provider.configure(&ChatSetting::Hooks, &mut out).unwrap();
        let list = request(&out, "hooks/list");
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": list["id"], "result": { "data": [] } }),
        );
        let hooks = snapshot.controls.hooks.as_ref().unwrap();
        assert!(!hooks.loading);
        assert!(hooks
            .error
            .as_deref()
            .unwrap()
            .contains("did not return hooks"));
        assert_eq!(snapshot.status, ChatStatus::Idle);
    }

    fn mcp_listed(provider: &mut CodexProvider, snapshot: &mut ChatSnapshot, out: &ProviderOutput) {
        let config = request(out, "config/read");
        assert_eq!(
            config["params"],
            json!({ "cwd": "/wt/a", "includeLayers": true })
        );
        let read = feed(
            provider,
            snapshot,
            json!({ "id": config["id"], "result": {
                "config": { "mcp_servers": { "linear": { "enabled": true } } },
                "layers": [{ "name": { "type": "user" }, "config": { "mcp_servers": { "linear": {} } } }]
            }}),
        );
        let first = request(&read, "mcpServerStatus/list");
        assert_eq!(first["params"]["threadId"], "th1");
        let page = feed(
            provider,
            snapshot,
            json!({ "id": first["id"], "result": {
                "data": [{ "name": "linear", "runtimeStatus": "starting", "authStatus": "unsupported", "tools": {} }],
                "nextCursor": "next"
            }}),
        );
        let second = request(&page, "mcpServerStatus/list");
        assert_eq!(second["params"]["cursor"], "next");
        feed(
            provider,
            snapshot,
            json!({ "id": second["id"], "result": {
                "data": [{ "name": "remote", "runtimeStatus": "authenticationRequired", "authStatus": "notLoggedIn", "tools": {} }],
                "nextCursor": null
            }}),
        );
    }

    #[test]
    fn mcp_servers_are_listed_toggled_and_reloaded_without_a_model_turn() {
        let (mut provider, mut snapshot) = resumed();
        assert!(provider
            .controls
            .commands
            .iter()
            .any(|command| command.name == "mcp" && command.action == CommandAction::Mcp));
        let mut out = ProviderOutput::default();
        provider.configure(&ChatSetting::Mcp, &mut out).unwrap();
        assert!(provider.controls.mcp.as_ref().unwrap().loading);
        let mut again = ProviderOutput::default();
        provider.configure(&ChatSetting::Mcp, &mut again).unwrap();
        assert!(again.writes.is_empty());
        mcp_listed(&mut provider, &mut snapshot, &out);
        let mcp = snapshot.controls.mcp.as_ref().unwrap();
        assert!(!mcp.loading && mcp.reconnects_all);
        let names: Vec<_> = mcp.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["linear", "remote"]);

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "mcpServer/startupStatus/updated", "params": { "threadId": "th1", "name": "linear", "status": "ready" } }),
        );
        let mcp = snapshot.controls.mcp.as_ref().unwrap();
        assert_eq!(mcp.servers[0].status, McpServerStatus::Connected);
        let ignored = feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "mcpServer/startupStatus/updated", "params": { "threadId": "th1", "name": "unknown", "status": "ready" } }),
        );
        assert!(ignored.events.is_empty());

        let mut out = ProviderOutput::default();
        provider
            .configure(
                &ChatSetting::McpServer(McpSetting {
                    server: "linear".into(),
                    action: McpAction::Disable,
                }),
                &mut out,
            )
            .unwrap();
        let write = request(&out, "config/batchWrite");
        assert_eq!(write["params"], mcp::codex_toggle_params("linear", false));
        let written = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": write["id"], "result": {} }),
        );
        let reload = request(&written, "config/mcpServer/reload");
        let reloaded = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": reload["id"], "result": {} }),
        );
        request(&reloaded, "config/read");
        assert!(!out.starts_turn && !written.starts_turn && !reloaded.starts_turn);
        assert_eq!(snapshot.status, ChatStatus::Idle);

        for setting in [
            ChatSetting::McpReconnectAll,
            ChatSetting::McpServer(McpSetting {
                server: "linear".into(),
                action: McpAction::Reconnect,
            }),
        ] {
            let mut out = ProviderOutput::default();
            provider.configure(&setting, &mut out).unwrap();
            request(&out, "config/mcpServer/reload");
        }
    }

    #[test]
    fn mcp_sign_in_shows_the_page_and_reloads_when_it_finishes() {
        let (mut provider, mut snapshot) = resumed();
        let sign_in = |provider: &mut CodexProvider| {
            let mut out = ProviderOutput::default();
            provider
                .configure(
                    &ChatSetting::McpServer(McpSetting {
                        server: "remote".into(),
                        action: McpAction::SignIn,
                    }),
                    &mut out,
                )
                .unwrap();
            request(&out, "mcpServer/oauth/login")
        };
        let login = sign_in(&mut provider);
        assert_eq!(
            login["params"],
            json!({ "name": "remote", "threadId": "th1" })
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": login["id"], "result": { "authorizationUrl": "https://auth.example/start" } }),
        );
        let mcp = snapshot.controls.mcp.as_ref().unwrap();
        assert_eq!(
            mcp.sign_in,
            Some(McpSignIn {
                server: "remote".into(),
                url: "https://auth.example/start".into()
            })
        );
        let other = feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "mcpServer/oauthLogin/completed", "params": { "name": "other", "success": true } }),
        );
        assert!(other.writes.is_empty());
        let done = feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "mcpServer/oauthLogin/completed", "params": { "name": "remote", "success": true } }),
        );
        request(&done, "config/mcpServer/reload");
        assert!(snapshot.controls.mcp.as_ref().unwrap().sign_in.is_none());

        let login = sign_in(&mut provider);
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": login["id"], "result": { "authorizationUrl": "https://auth.example/start" } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "method": "mcpServer/oauthLogin/completed", "params": { "name": "remote", "success": false, "error": "denied" } }),
        );
        let mcp = snapshot.controls.mcp.as_ref().unwrap();
        assert_eq!(mcp.error.as_deref(), Some("denied"));
        assert!(mcp.sign_in.is_none());

        let login = sign_in(&mut provider);
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": login["id"], "error": { "code": -32000, "message": "no OAuth" } }),
        );
        assert!(snapshot.controls.mcp.as_ref().unwrap().sign_in.is_none());

        let login = sign_in(&mut provider);
        let refreshed = feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": login["id"], "result": {} }),
        );
        request(&refreshed, "config/read");
    }

    #[test]
    fn mcp_errors_are_visible_without_changing_conversation_status() {
        let (mut provider, mut snapshot) = resumed();
        for (code, message) in [(-32601, "unknown method"), (-32000, "Config is read-only")] {
            let mut out = ProviderOutput::default();
            provider.configure(&ChatSetting::Mcp, &mut out).unwrap();
            feed(
                &mut provider,
                &mut snapshot,
                json!({ "id": request(&out, "config/read")["id"], "error": { "code": code, "message": message } }),
            );
            let mcp = snapshot.controls.mcp.as_ref().unwrap();
            assert!(!mcp.loading);
            assert!(mcp.error.as_deref().unwrap().contains(if code == -32601 {
                "update codex-cli"
            } else {
                message
            }));
            assert_eq!(snapshot.status, ChatStatus::Idle);
        }
        let quiet = feed(
            &mut CodexProvider::new("/wt/a".into(), Vec::new(), None),
            &mut snapshot,
            json!({ "method": "mcpServer/startupStatus/updated", "params": { "name": "linear", "status": "ready" } }),
        );
        assert!(quiet.events.is_empty());
    }

    #[test]
    fn other_rate_limit_errors_are_shown_without_marking_unsupported() {
        let (mut provider, mut snapshot) = resumed();
        let mut out = ProviderOutput::default();
        provider.refresh_usage(&mut out).unwrap();
        let id = request(&out, "account/rateLimits/read")["id"].clone();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "id": id, "error": { "code": -32000, "message": "backend down" } }),
        );
        let usage = snapshot.controls.usage.unwrap();
        assert!(!usage.supported);
        assert_eq!(usage.error.as_deref(), Some("backend down"));
    }
}

#[cfg(test)]
#[path = "codex_elicitation_tests.rs"]
mod elicitation_tests;
