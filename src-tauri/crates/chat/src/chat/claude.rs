//! Claude through the installed `claude` CLI in print mode with stream-json on both pipes.
//! Verified against Claude Code 2.1.280: `--permission-prompt-tool stdio` turns every permission
//! prompt into a `can_use_tool` control request answered over stdin, and `--session-id` /
//! `--resume` pin the conversation. The CLI does not replay history on resume, so the transcript
//! is read back from its session file.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use super::mcp;
use super::model::*;
use super::preferences::{ModelSelection, StartKind, StartSelection, StartSetting};
use super::scheduled_wakes::ScheduledWakes;
use super::sent_images;
use super::shell;
use crate::agents::permission::PendingDefault;
use wtm_base::agent_session::BlockKind;

const ASK_USER_TOOL: &str = "AskUserQuestion";
const TODO_TOOL: &str = "TodoWrite";
const EXIT_PLAN_TOOL: &str = "ExitPlanMode";
const AGENT_TOOLS: [&str; 2] = ["Agent", "Task"];
/// Makes the CLI forward subagents' text and thinking, not only their tool calls.
pub(crate) const FORWARD_SUBAGENT_TEXT_ENV: &str = "CLAUDE_CODE_FORWARD_SUBAGENT_TEXT";

enum Control {
    Initialize,
    Settings,
    StartWith(StartSetting),
    Mode(String),
    Rename,
    ContextUsage,
    Usage,
    SessionCost,
    McpStatus,
    McpChange,
    McpSignIn(String),
    Interrupt,
    /// The model or effort the user changed to.
    Select(StartKind, String),
}

pub struct ClaudeProvider {
    fork_start: bool,
    /// The conversation already has a transcript, whatever becomes of this session.
    resumed: bool,
    session_id: String,
    turns: u32,
    /// Messages sent mid-turn, steered ones first; a steer interrupts the turn so it runs next.
    queued: VecDeque<QueuedMessage>,
    interrupting: bool,
    controls: ChatControls,
    initial_selection: StartSelection,
    calls: HashMap<String, Control>,
    blocks: HashMap<u64, String>,
    block_counts: BlockCounts,
    requests: HashMap<String, Value>,
    resolved_models: Vec<(String, String)>,
    command_list: Value,
    terminal_commands: Value,
    errors: u64,
    control_ids: u64,
    usage: PlanUsage,
    usage_in_flight: bool,
    last_event_usage_request: Option<Instant>,
    /// When the usage limit that refused the turn in progress renews, in unix seconds.
    limit_resets_at: Option<i64>,
    /// Why Claude's service refused the turn in progress.
    blocked: Option<BlockKind>,
    /// Background subagents still run, per the last `background_tasks_changed`.
    background_agents: bool,
    /// Other background work, such as commands, still runs, per the last `background_tasks_changed`.
    background_work: bool,
    scheduled_wakes: ScheduledWakes,
    /// The summary closing the last message's work; the turns Claude starts on its own add to it.
    work_summary: Option<ChatItem>,
    /// The Agent tool call that launched each subagent task, by task id.
    agent_calls: HashMap<String, String>,
    /// Sent ahead of the next message: the digest of the conversation this one continues, then
    /// the commands the user ran.
    context: Vec<String>,
    retrying: bool,
    compacting: bool,
    /// What the last notice said about MCP servers and plugins that didn't load.
    load_failures: String,
}

struct QueuedMessage {
    item: ChatItem,
    content: Value,
    /// Slash commands run as sent: context ahead of them would hide the command.
    command: bool,
    text: String,
    images: Vec<ChatImage>,
    saved_images: Vec<PathBuf>,
    context: Vec<String>,
    /// Waits while the user edits it, even when its turn comes.
    held: bool,
}

impl QueuedMessage {
    fn new(id: &str, text: &str, images: &[ChatImage], context: Vec<String>) -> Self {
        let saved_images = sent_images::store_all(images);
        let mut message = Self {
            item: ChatItem::new(id, ItemKind::User, "").with_images(&saved_images),
            content: Value::Null,
            command: false,
            text: String::new(),
            images: images.to_vec(),
            saved_images,
            context,
            held: false,
        };
        message.rewrite(text);
        message
    }

    fn rewrite(&mut self, text: &str) {
        let content = user_content(text, &self.images);
        self.content = self.context.iter().rev().fold(content, |content, context| {
            with_context(context.clone(), content)
        });
        let unsaved = self.images.len() - self.saved_images.len();
        self.item.text = user_display_text(text, unsaved);
        self.command = text.starts_with('/');
        self.text = text.to_string();
    }

    fn steered(&self) -> bool {
        self.item.status.as_deref() == Some(STEERED)
    }
}

const UNANSWERED_MESSAGE: &str = "No one answered in time, so this was denied.";
/// Claude's own trace of an interrupted turn, kept out of the errors it reports.
const DIAGNOSTIC_PREFIX: &str = "[ede_diagnostic]";
/// The note Claude Code records in the transcript where a turn was interrupted.
const INTERRUPT_MARKER: &str = "[Request interrupted by user";
const UNSUPPORTED_CONTROL: &str = "Unsupported control request";
const EVENT_USAGE_INTERVAL: Duration = Duration::from_secs(30);
const SUBSCRIPTION_CACHE_TTL: Duration = Duration::from_secs(60 * 60);

/// Claude Code over stdio: one stream-json message per line in both directions.
pub(crate) const HEADLESS_ARGS: [&str; 6] = [
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
];

pub fn launch_args(
    session_id: &str,
    resume: bool,
    extra_dirs: &[String],
    permission: &[String],
) -> Vec<String> {
    let mut args: Vec<String> = HEADLESS_ARGS
        .iter()
        .chain(&[
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--thinking-display",
            "summarized",
        ])
        .map(|arg| arg.to_string())
        .chain(permission.iter().cloned())
        .collect();
    args.push(if resume { "--resume" } else { "--session-id" }.to_string());
    args.push(session_id.to_string());
    for dir in extra_dirs {
        args.push("--add-dir".to_string());
        args.push(dir.clone());
    }
    args
}

impl ClaudeProvider {
    pub fn new(session_id: String) -> Self {
        Self {
            fork_start: false,
            resumed: false,
            session_id,
            turns: 0,
            queued: VecDeque::new(),
            interrupting: false,
            controls: ChatControls::default(),
            initial_selection: StartSelection::default(),
            calls: HashMap::new(),
            blocks: HashMap::new(),
            block_counts: BlockCounts::default(),
            requests: HashMap::new(),
            resolved_models: Vec::new(),
            command_list: Value::Null,
            terminal_commands: Value::Null,
            errors: 0,
            control_ids: 0,
            usage: PlanUsage::default(),
            usage_in_flight: false,
            last_event_usage_request: None,
            limit_resets_at: None,
            blocked: None,
            background_agents: false,
            background_work: false,
            scheduled_wakes: ScheduledWakes::default(),
            work_summary: None,
            agent_calls: HashMap::new(),
            context: Vec::new(),
            retrying: false,
            compacting: false,
            load_failures: String::new(),
        }
    }

    pub fn forking(mut self) -> Self {
        self.fork_start = true;
        self
    }

    pub fn resuming(mut self, resumed: bool) -> Self {
        self.resumed = resumed;
        self
    }

    pub fn with_wakes(mut self, scheduled: ScheduledWakes) -> Self {
        self.scheduled_wakes = scheduled;
        self
    }

    pub fn continuing(mut self, handoff: Option<String>) -> Self {
        self.context.extend(handoff);
        self
    }

    fn begin_turn(&mut self, message: QueuedMessage, out: &mut ProviderOutput) {
        out.starts_turn = true;
        self.work_summary = None;
        out.write(json!({
            "type": "user", "uuid": message.item.id,
            "message": { "role": "user", "content": message.content },
            "parent_tool_use_id": null, "session_id": self.session_id,
        }));
        if is_compact_command(&message.text) {
            out.event(ChatEvent::Remove {
                id: message.item.id,
            });
        } else {
            out.upsert(message.item);
        }
        self.turns = 1;
        out.status(ChatStatus::Busy);
    }

    /// Claude ends its turn while background subagents run and wakes for each one that reports
    /// back, so they keep the chat working until a turn ends with none left. Other background work,
    /// such as commands, wakes it the same way, or never, as a server does; it only shows, and
    /// lasts until the turn that reads it ends, so the chat doesn't read as done before its reply.
    fn track_background_tasks(&mut self, tasks: &Value, out: &mut ProviderOutput) {
        let tasks: Vec<&Value> = tasks
            .as_array()
            .into_iter()
            .flatten()
            .filter(|task| task["ambient"] != true)
            .collect();
        self.background_agents = tasks.iter().any(|task| task["task_type"] == "local_agent");
        if self.background_agents {
            out.background_agents = Some(true);
        }
        self.background_work = tasks.iter().any(|task| task["task_type"] != "local_agent");
        if self.background_work {
            out.background_work = Some(true);
        }
    }

    /// Claude starts a turn on its own to read a finished subagent's report or command's output;
    /// messages sent meanwhile wait for it, as in any other turn.
    fn begin_wake_turn(&mut self, snapshot: &ChatSnapshot, out: &mut ProviderOutput) {
        if self.turns == 0 && (snapshot.background_agents || snapshot.background_work) {
            self.turns = 1;
            self.withdraw_work_summary(out);
            out.status(ChatStatus::Busy);
        }
    }

    fn withdraw_work_summary(&self, out: &mut ProviderOutput) {
        if let Some(summary) = &self.work_summary {
            out.event(ChatEvent::Remove {
                id: summary.id.clone(),
            });
        }
    }

    fn summarize_work(
        &mut self,
        duration_ms: Option<u64>,
        cost_usd: Option<f64>,
        out: &mut ProviderOutput,
    ) {
        self.withdraw_work_summary(out);
        let (earlier_duration, earlier_cost) =
            self.work_summary.take().map_or((None, None), |earlier| {
                (earlier.duration_ms, earlier.cost_usd)
            });
        self.work_summary = ChatItem::turn_summary(
            sum_reported(earlier_duration, duration_ms),
            sum_reported(earlier_cost, cost_usd),
        );
        if let Some(summary) = &self.work_summary {
            out.upsert(summary.clone());
        }
    }

    fn control(&mut self, out: &mut ProviderOutput, call: Control, request: Value) {
        self.control_ids += 1;
        let id = format!("wm-{}", self.control_ids);
        self.calls.insert(id.clone(), call);
        out.write(json!({ "type": "control_request", "request_id": id, "request": request }));
    }

    fn restoring_selection(&self) -> bool {
        !self.initial_selection.is_empty()
            || self
                .calls
                .values()
                .any(|call| matches!(call, Control::StartWith(_)))
    }

    fn read_initial_settings(&mut self, out: &mut ProviderOutput) {
        self.control(out, Control::Settings, json!({ "subtype": "get_settings" }));
        self.control(
            out,
            Control::ContextUsage,
            json!({ "subtype": "get_context_usage", "detail": "summary" }),
        );
    }

    fn offers_effort(&self, effort: &str) -> bool {
        let model = self.controls.model.as_deref().unwrap_or("default");
        let model = self.model_option(model);
        let listed = self.controls.models.iter().find(|m| m.id == model);
        listed.map_or(true, |m| {
            m.efforts.is_empty() || m.efforts.iter().any(|level| level == effort)
        })
    }

    /// Applies the next setting the session starts with; it takes messages once none is left.
    /// Claude accepts any effort and ignores the ones it does not know, so those are told here.
    fn apply_initial_selection(&mut self, out: &mut ProviderOutput) {
        let Some(next) = self.initial_selection.take_next() else {
            self.finish_restoring_selection(out);
            return;
        };
        if next.required
            && matches!(next.kind, StartKind::Effort)
            && !self.offers_effort(&next.value)
        {
            let reason = "Claude does not offer it for this model";
            self.refuse_initial_selection(next, reason, out);
            return;
        }
        let request = match next.kind {
            StartKind::Model => json!({ "subtype": "set_model", "model": next.value }),
            StartKind::Effort => {
                json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": next.value } })
            }
        };
        self.control(out, Control::StartWith(next), request);
    }

    fn refuse_initial_selection(
        &mut self,
        refused: StartSetting,
        message: &str,
        out: &mut ProviderOutput,
    ) {
        if refused.required {
            self.initial_selection = StartSelection::default();
            out.blocked = unchecked_model(message);
            out.status(ChatStatus::Failed {
                message: refused.refusal(message),
            });
            return;
        }
        out.upsert(self.error_item(message));
        self.initial_selection.keep_required();
        self.apply_initial_selection(out);
    }

    /// A new conversation counts once the session can take its first message: Claude keeps nothing
    /// of one refused before.
    fn report_conversation(&self, out: &mut ProviderOutput) {
        if !self.fork_start {
            out.conversation = Some(self.session_id.clone());
        }
    }

    fn finish_restoring_selection(&mut self, out: &mut ProviderOutput) {
        self.read_initial_settings(out);
        self.report_conversation(out);
        if self.fork_start {
            out.history_result = Some(Ok(()));
        }
        out.controls(&self.controls);
        out.status(ChatStatus::Idle);
    }

    fn handle_control_response(&mut self, response: &Value, out: &mut ProviderOutput) {
        let Some(call) = response["request_id"]
            .as_str()
            .and_then(|id| self.calls.remove(id))
        else {
            return;
        };
        if response["subtype"] != "success" {
            if matches!(call, Control::Initialize) && self.fork_start {
                let message = response["error"]
                    .as_str()
                    .unwrap_or("Claude could not start the fork")
                    .to_string();
                out.history_result = Some(Err(message.clone()));
                out.status(ChatStatus::Failed { message });
                return;
            }
            let refusal = response["error"]
                .as_str()
                .unwrap_or("Claude could not apply the model selection");
            if let Control::StartWith(refused) = call {
                self.refuse_initial_selection(refused, refusal, out);
                return;
            }
            if matches!(call, Control::Initialize) && !self.initial_selection.is_empty() {
                self.initial_selection.keep_required();
                match self.initial_selection.take_next() {
                    Some(required) => self.refuse_initial_selection(required, refusal, out),
                    None => self.finish_restoring_selection(out),
                }
                return;
            }
            if let Control::Interrupt = call {
                self.interrupting = false;
            }
            if let Control::Usage = call {
                self.usage_in_flight = false;
                let error = response["error"]
                    .as_str()
                    .unwrap_or("Could not read plan usage");
                if error.contains(UNSUPPORTED_CONTROL) {
                    self.usage.supported = false;
                    self.usage.error = None;
                } else {
                    self.usage.error = Some(error.to_string());
                }
                self.publish_usage(out);
            }
            if matches!(
                call,
                Control::McpStatus | Control::McpChange | Control::McpSignIn(_)
            ) {
                let error = response["error"]
                    .as_str()
                    .unwrap_or("The MCP request failed");
                mcp::failed(&mut self.controls.mcp, error.to_string());
                out.controls(&self.controls);
                return;
            }
            let fallback = match call {
                Control::Mode(_) => Some("Could not change permission mode"),
                Control::Rename => Some("Could not rename the conversation"),
                Control::Select(StartKind::Model, _) => Some("Could not change the model"),
                Control::Select(StartKind::Effort, _) => Some("Could not change the effort"),
                _ => None,
            };
            if let Some(fallback) = fallback {
                let message = response["error"].as_str().unwrap_or(fallback);
                let item = self.error_item(message);
                out.upsert(item);
            }
            return;
        }
        let body = &response["response"];
        match call {
            Control::Initialize => {
                if self.fork_start && self.initial_selection.is_empty() {
                    out.status(ChatStatus::Idle);
                    out.history_result = Some(Ok(()));
                }
                self.controls.models = body["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|model| {
                        Some(ModelOption {
                            id: model["value"].as_str()?.to_string(),
                            label: model["displayName"]
                                .as_str()
                                .or(model["value"].as_str())?
                                .to_string(),
                            description: model["description"].as_str().map(String::from),
                            efforts: model["supportedEffortLevels"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|e| e.as_str().map(String::from))
                                .collect(),
                            images: true,
                        })
                    })
                    .collect();
                self.resolved_models = body["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| {
                        Some((
                            m["value"].as_str()?.to_string(),
                            m["resolvedModel"].as_str()?.to_string(),
                        ))
                    })
                    .collect();
                let auto = body["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|m| m["supportsAutoMode"] == true);
                self.controls.modes = permission_modes(auto);
                if let Some(mode) = body["current_permission_mode"].as_str() {
                    self.select_mode(mode);
                }
                self.command_list = body["commands"].clone();
                self.controls.commands = commands(&self.command_list, &self.terminal_commands);
                let account = &body["account"];
                self.usage.plan = account["subscriptionType"].as_str().map(String::from);
                self.usage.account = account["email"].as_str().map(String::from);
                if self.controls.usage.is_some() {
                    self.controls.usage = Some(self.usage.clone());
                }
                out.controls(&self.controls);
                if !self.initial_selection.is_empty() {
                    self.apply_initial_selection(out);
                }
            }
            Control::Usage => {
                self.usage_in_flight = false;
                self.usage.supported = true;
                self.usage.error = None;
                self.usage.windows = usage_windows(&body["rate_limits"]);
                self.publish_usage(out);
            }
            Control::SessionCost => {
                self.usage.session = body["text"].as_str().map(String::from);
                if self.controls.usage.is_some() {
                    self.publish_usage(out);
                }
            }
            Control::StartWith(applied) => {
                self.adopt_selection(applied.kind, applied.value);
                self.apply_initial_selection(out);
            }
            Control::Settings => {
                let applied = &body["applied"];
                if self.controls.model.is_none() {
                    self.controls.model = body["effective"]["model"]
                        .as_str()
                        .or(applied["model"].as_str())
                        .map(|model| self.model_option(model));
                }
                if self.controls.effort.is_none() {
                    self.controls.effort = applied["effort"].as_str().map(String::from);
                }
                out.controls(&self.controls);
            }
            Control::ContextUsage => {
                let model_window = body["rawMaxTokens"].as_u64().or(body["maxTokens"].as_u64());
                if let (Some(used), Some(max)) = (body["totalTokens"].as_u64(), model_window) {
                    self.controls.context = Some(ContextUsage { used, max });
                    out.controls(&self.controls);
                }
            }
            Control::Mode(mode) => {
                self.select_mode(&mode);
                out.controls(&self.controls);
            }
            Control::McpStatus => {
                mcp::listed(&mut self.controls.mcp, mcp::claude_servers(body));
                out.controls(&self.controls);
            }
            Control::McpChange => self.refresh_mcp(out),
            Control::McpSignIn(server) => match body["authUrl"].as_str() {
                Some(url) if body["requiresUserAction"] != false => {
                    let mcp = self.controls.mcp.get_or_insert_with(Default::default);
                    mcp.loading = false;
                    mcp.sign_in = Some(McpSignIn {
                        server,
                        url: url.to_string(),
                    });
                    out.controls(&self.controls);
                }
                _ => self.refresh_mcp(out),
            },
            Control::Select(kind, value) => {
                self.adopt_selection(kind, value);
                out.controls(&self.controls);
            }
            Control::Rename | Control::Interrupt => {}
        }
    }

    fn adopt_selection(&mut self, kind: StartKind, value: String) {
        match kind {
            StartKind::Model => self.controls.model = Some(value),
            StartKind::Effort => self.controls.effort = Some(value),
        }
    }

    fn refresh_mcp(&mut self, out: &mut ProviderOutput) {
        mcp::loading(&mut self.controls.mcp, false);
        out.controls(&self.controls);
        self.control(out, Control::McpStatus, json!({ "subtype": "mcp_status" }));
    }

    fn change_mcp_server(&mut self, setting: &McpSetting, out: &mut ProviderOutput) {
        let server = setting.server.clone();
        let (call, request) = match setting.action {
            McpAction::Reconnect => (
                Control::McpChange,
                json!({ "subtype": "mcp_reconnect", "serverName": server }),
            ),
            McpAction::Enable | McpAction::Disable => (
                Control::McpChange,
                json!({ "subtype": "mcp_toggle", "serverName": server, "enabled": setting.action == McpAction::Enable }),
            ),
            McpAction::SignIn => (
                Control::McpSignIn(server.clone()),
                json!({ "subtype": "mcp_authenticate", "serverName": server }),
            ),
        };
        let mcp = mcp::loading(&mut self.controls.mcp, false);
        mcp.sign_in = None;
        out.controls(&self.controls);
        self.control(out, call, request);
    }

    /// Settings report the configured alias or the resolved id; the picker lists aliases.
    fn should_refresh_usage_for_event(&self) -> bool {
        let unsupported = self
            .controls
            .usage
            .as_ref()
            .is_some_and(|u| !u.supported && u.error.is_none());
        let recent = self
            .last_event_usage_request
            .is_some_and(|at| at.elapsed() < EVENT_USAGE_INTERVAL);
        !unsupported && !recent && !self.usage_in_flight
    }

    fn publish_usage(&mut self, out: &mut ProviderOutput) {
        self.controls.usage = Some(self.usage.clone());
        out.controls(&self.controls);
    }

    fn request_usage(&mut self, out: &mut ProviderOutput) {
        if self.usage_in_flight {
            return;
        }
        self.usage_in_flight = true;
        self.control(
            out,
            Control::Usage,
            json!({ "subtype": "get_usage", "skip_behaviors": true }),
        );
    }

    fn model_option(&self, model: &str) -> String {
        if self.controls.models.iter().any(|m| m.id == model) {
            return model.to_string();
        }
        self.resolved_models
            .iter()
            .find(|(alias, resolved)| resolved == model && alias != "default")
            .map(|(alias, _)| alias.clone())
            .unwrap_or_else(|| model.to_string())
    }

    fn select_mode(&mut self, mode: &str) {
        if !self.controls.modes.iter().any(|m| m.id == mode) {
            self.controls
                .modes
                .push(ModeOption::new(mode, mode, "From your Claude settings"));
        }
        self.controls.mode = Some(mode.to_string());
    }

    fn track_todos(&mut self, message: &Value, out: &mut ProviderOutput) {
        let todos = message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|block| block["type"] == "tool_use" && block["name"] == TODO_TOOL);
        if let Some(block) = todos {
            self.controls.todos = block["input"]["todos"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|todo| TodoItem {
                    text: todo["content"].as_str().unwrap_or_default().to_string(),
                    status: match todo["status"].as_str() {
                        Some("in_progress") => "inProgress",
                        Some("completed") => "completed",
                        _ => "pending",
                    }
                    .to_string(),
                })
                .collect();
            out.controls(&self.controls);
        }
    }

    fn request_interrupt(&mut self, out: &mut ProviderOutput) {
        if self.turns > 0 && !self.interrupting {
            self.interrupting = true;
            self.control(out, Control::Interrupt, json!({ "subtype": "interrupt" }));
        }
    }

    /// The next queued message starts the following turn, told to resume the work if a steer cut
    /// this one; a steer still queued cuts that turn in turn.
    fn begin_next_turn(&mut self, interrupted: bool, out: &mut ProviderOutput) {
        self.interrupting = false;
        let Some(mut message) = self
            .queued
            .iter()
            .position(|message| !message.held)
            .and_then(|index| self.queued.remove(index))
        else {
            out.status(ChatStatus::Idle);
            return;
        };
        if interrupted && message.steered() && !message.command {
            message.content = with_context(STEER_CONTEXT.to_string(), message.content);
        }
        self.begin_turn(message, out);
        if self.queued.iter().any(QueuedMessage::steered) {
            self.request_interrupt(out);
        }
    }

    fn message(&mut self, text: &str, images: &[ChatImage]) -> QueuedMessage {
        let message_id = uuid::Uuid::new_v4().to_string();
        QueuedMessage::new(&message_id, text, images, std::mem::take(&mut self.context))
    }

    /// Runs the message after the steers already waiting, once Claude confirms it stopped.
    fn queue_steer(&mut self, mut message: QueuedMessage, out: &mut ProviderOutput) {
        message.item.status = Some(STEERED.into());
        out.upsert(message.item.clone());
        let position = self
            .queued
            .iter()
            .position(|queued| !queued.steered())
            .unwrap_or(self.queued.len());
        self.queued.insert(position, message);
        self.request_interrupt(out);
    }

    fn queued_index(&self, item_id: &str) -> Result<usize, String> {
        self.queued
            .iter()
            .position(|message| message.item.id == item_id && !message.steered())
            .ok_or_else(|| "That message is no longer queued".into())
    }

    fn take_queued(&mut self, item_id: &str) -> Result<QueuedMessage, String> {
        let index = self.queued_index(item_id)?;
        Ok(self.queued.remove(index).unwrap())
    }

    fn error_item(&mut self, message: impl Into<String>) -> ChatItem {
        self.errors += 1;
        ChatItem::new(format!("error-{}", self.errors), ItemKind::Error, message)
    }

    fn end_retry_on_response(&mut self, message: &Value, out: &mut ProviderOutput) {
        let response = matches!(
            message["type"].as_str(),
            Some("stream_event" | "assistant" | "user" | "result")
        );
        if self.retrying && response {
            self.retrying = false;
            out.event(ChatEvent::Retry { retry: None });
        }
    }

    /// Every turn's `system/init` lists them again, so the notice only changes when they do, and
    /// then moves to the current turn.
    fn report_load_failures(&mut self, init: &Value, out: &mut ProviderOutput) {
        let failures = load_failures(init);
        if failures == self.load_failures {
            return;
        }
        out.event(ChatEvent::Remove {
            id: LOAD_FAILURES_ID.into(),
        });
        if !failures.is_empty() {
            out.upsert(ChatItem::new(LOAD_FAILURES_ID, ItemKind::Notice, &failures));
        }
        self.load_failures = failures;
    }

    fn set_compacting(&mut self, compacting: bool, out: &mut ProviderOutput) {
        if self.compacting != compacting {
            self.compacting = compacting;
            out.event(ChatEvent::Compacting { compacting });
        }
    }

    /// Takes the place of the `/compact` that asked for it, as Codex shows its compactions.
    fn finish_compaction(&mut self, message: &Value, out: &mut ProviderOutput) {
        self.set_compacting(false, out);
        let id = message["uuid"]
            .as_str()
            .map_or_else(|| uuid::Uuid::new_v4().to_string(), String::from);
        out.upsert(compaction_notice(&id));
        self.control(
            out,
            Control::ContextUsage,
            json!({ "subtype": "get_context_usage", "detail": "summary" }),
        );
    }

    fn handle_stream_event(
        &mut self,
        event: &Value,
        snapshot: &ChatSnapshot,
        out: &mut ProviderOutput,
    ) {
        let message_id = || {
            event["message"]["id"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        match event["type"].as_str() {
            Some("message_start") => {
                self.blocks.clear();
                self.blocks.insert(u64::MAX, message_id());
            }
            Some("content_block_start") => {
                let index = event["index"].as_u64().unwrap_or_default();
                let Some(message) = self.blocks.get(&u64::MAX).cloned() else {
                    return;
                };
                let id = format!("{message}:{index}");
                let kind = match event["content_block"]["type"].as_str() {
                    Some("text") => ItemKind::Assistant,
                    Some("thinking") => ItemKind::Reasoning,
                    _ => return,
                };
                self.blocks.insert(index, id.clone());
                if snapshot.item(&id).is_none() {
                    let mut item = ChatItem::new(id, kind, "");
                    if kind == ItemKind::Reasoning {
                        item.status = Some("inProgress".into());
                    }
                    out.upsert(item);
                }
            }
            Some("content_block_stop") => {
                let index = event["index"].as_u64().unwrap_or_default();
                if let Some(item) = self.blocks.get(&index).and_then(|id| snapshot.item(id)) {
                    if item.kind == ItemKind::Reasoning {
                        out.upsert(item.clone().with_status("completed"));
                    }
                }
            }
            Some("content_block_delta") => {
                let index = event["index"].as_u64().unwrap_or_default();
                let Some(id) = self.blocks.get(&index).cloned() else {
                    return;
                };
                let delta = &event["delta"];
                let text = delta["text"].as_str().or(delta["thinking"].as_str());
                if let Some(text) = text {
                    out.event(ChatEvent::Delta {
                        id,
                        field: DeltaField::Text,
                        delta: text.to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_control_request(&mut self, message: &Value, out: &mut ProviderOutput) {
        let Some(id) = message["request_id"].as_str() else {
            return;
        };
        let request = &message["request"];
        if request["subtype"] != "can_use_tool" {
            out.write(json!({
                "type": "control_response",
                "response": { "subtype": "error", "request_id": id, "error": "Not supported by WorktreeManager chat" },
            }));
            return;
        }
        let tool = request["tool_name"].as_str().unwrap_or("tool");
        let input = &request["input"];
        let pending = if tool == EXIT_PLAN_TOOL {
            PendingRequest {
                id: id.to_string(),
                title: "Claude's plan is ready".into(),
                detail: input["plan"].as_str().map(String::from),
                format: DetailFormat::Markdown,
                kind: PendingKind::Approval {
                    decisions: vec![
                        Decision::new("allow", "Approve plan"),
                        Decision::new("deny", "Keep planning"),
                    ],
                    feedback: true,
                    editable_plan: input["plan"].as_str().is_some(),
                },
            }
        } else if tool == ASK_USER_TOOL {
            PendingRequest {
                id: id.to_string(),
                title: "Claude has a question".into(),
                detail: None,
                format: DetailFormat::Text,
                kind: PendingKind::Question {
                    questions: input["questions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(map_question)
                        .collect(),
                },
            }
        } else {
            let mut decisions = vec![Decision::new("allow", "Approve")];
            if request["permission_suggestions"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
            {
                decisions.push(Decision::new("allowAlways", "Always allow"));
            }
            decisions.push(Decision::new("deny", "Reject"));
            decisions.push(Decision::new("denyAndStop", "Reject and stop"));
            PendingRequest {
                id: id.to_string(),
                title: request["title"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| format!("Allow {tool}?")),
                detail: tool_summary(tool, input)
                    .or_else(|| request["description"].as_str().map(String::from)),
                format: if tool == "Edit" {
                    DetailFormat::Diff
                } else {
                    DetailFormat::Text
                },
                kind: PendingKind::Approval {
                    decisions,
                    feedback: true,
                    editable_plan: false,
                },
            }
        };
        self.requests.insert(id.to_string(), request.clone());
        out.event(ChatEvent::Pending { request: pending });
    }
}

impl ChatProvider for ClaudeProvider {
    fn restore_selection(&mut self, selection: ModelSelection) {
        self.initial_selection.restore(selection);
    }

    fn require_selection(&mut self, selection: ModelSelection) {
        self.initial_selection.require(selection);
    }

    fn start(&mut self, out: &mut ProviderOutput) {
        if self.resumed || self.initial_selection.is_empty() {
            self.report_conversation(out);
        }
        self.control(out, Control::Initialize, json!({ "subtype": "initialize" }));
        if self.initial_selection.is_empty() {
            self.read_initial_settings(out);
        }
        out.status(if self.fork_start || !self.initial_selection.is_empty() {
            ChatStatus::Starting
        } else {
            ChatStatus::Idle
        });
    }

    fn handle_line(&mut self, line: &str, snapshot: &ChatSnapshot, out: &mut ProviderOutput) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return;
        };
        self.end_retry_on_response(&message, out);
        match message["type"].as_str() {
            Some("stream_event") => self.handle_stream_event(&message["event"], snapshot, out),
            Some("assistant") => {
                let parent = message["parent_tool_use_id"].as_str();
                if parent.is_none() {
                    self.blocked = refusal(&message["error"]);
                    self.track_todos(&message["message"], out);
                }
                let run = parent.filter(|id| is_agent_run(&snapshot.items, id));
                for item in self.block_counts.items(&message["message"]) {
                    out.upsert(item.with_parent(run));
                }
            }
            Some("system") if message["subtype"] == "init" => {
                self.terminal_commands = message["terminal_slash_commands"].clone();
                self.controls.commands = commands(&self.command_list, &self.terminal_commands);
                if let Some(mode) = message["permissionMode"].as_str() {
                    self.select_mode(mode);
                }
                out.controls(&self.controls);
                self.report_load_failures(&message, out);
                self.begin_wake_turn(snapshot, out);
            }
            Some("system") if message["subtype"] == "api_retry" => {
                self.retrying = true;
                out.event(ChatEvent::Retry {
                    retry: Some(api_retry(&message)),
                });
            }
            Some("system") if message["subtype"] == "status" => {
                self.set_compacting(message["status"] == "compacting", out)
            }
            Some("system") if message["subtype"] == "compact_boundary" => {
                self.finish_compaction(&message, out)
            }
            Some("system") if message["subtype"] == "background_tasks_changed" => {
                self.track_background_tasks(&message["tasks"], out)
            }
            Some("system") if message["subtype"] == "task_notification" => {
                let call = message["tool_use_id"].as_str().or_else(|| {
                    let task = message["task_id"].as_str()?;
                    self.agent_calls.get(task).map(String::as_str)
                });
                let report = message["summary"].as_str().unwrap_or_default();
                let status = message["status"].as_str().unwrap_or_default();
                if let Some(item) = call.and_then(|id| finished_agent(snapshot, id, status, report))
                {
                    out.upsert(item);
                }
            }
            Some("control_response") => self.handle_control_response(&message["response"], out),
            Some("user") => {
                let launch = &message["tool_use_result"];
                self.scheduled_wakes.track(launch, SystemTime::now());
                for block in message["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if block["type"] == "tool_result" {
                        if let (Some(task), Some(call)) =
                            (launch["agentId"].as_str(), block["tool_use_id"].as_str())
                        {
                            self.agent_calls.insert(task.into(), call.into());
                        }
                        if let Some(item) = tool_result(block, launch, snapshot) {
                            out.upsert(item);
                        }
                    }
                }
            }
            Some("control_request") => self.handle_control_request(&message, out),
            Some("control_cancel_request") => {
                if let Some(id) = message["request_id"].as_str() {
                    self.requests.remove(id);
                    out.event(ChatEvent::Resolved { id: id.to_string() });
                }
            }
            Some("rate_limit_event") => {
                self.limit_resets_at = rejected_until(&message["rate_limit_info"]);
                if self.should_refresh_usage_for_event() {
                    self.last_event_usage_request = Some(Instant::now());
                    self.request_usage(out)
                }
            }
            Some("result") => {
                self.set_compacting(false, out);
                let interrupted = interrupted_result(&message);
                out.completes_turn = true;
                out.interrupted = interrupted;
                let refused = self.blocked.take();
                out.blocked = refused.filter(|_| message["is_error"] == true && !interrupted);
                out.denials.extend(permission_denials(&message));
                out.background_agents = Some(self.background_agents);
                out.background_work = Some(self.background_work);
                self.turns = self.turns.saturating_sub(1);
                let limit_resets_at =
                    rejected_until(&message["api_error_params"]["rate_limit_info"])
                        .or(self.limit_resets_at.take());
                if let Some(item) = structured_reply(&message) {
                    out.upsert(item);
                }
                if interrupted {
                    out.upsert(ChatItem::interrupted(format!(
                        "interrupted-{}",
                        uuid::Uuid::new_v4()
                    )));
                } else if message["is_error"] == true && !finished_with_unchecked_actions(&message)
                {
                    let text = message["result"]
                        .as_str()
                        .map(String::from)
                        .or_else(|| {
                            message["errors"].as_array().map(|errors| {
                                errors
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .filter(|error| !error.starts_with(DIAGNOSTIC_PREFIX))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                        })
                        .filter(|text| !text.is_empty())
                        .unwrap_or_else(|| "Claude stopped with an error".to_string());
                    let item = self.error_item(text).with_limit_resets_at(limit_resets_at);
                    out.upsert(item);
                }
                self.summarize_work(message["duration_ms"].as_u64(), turn_cost(&message), out);
                self.control(
                    out,
                    Control::ContextUsage,
                    json!({ "subtype": "get_context_usage", "detail": "summary" }),
                );
                if self.turns == 0 {
                    self.begin_next_turn(interrupted, out);
                }
            }
            _ => {}
        }
    }

    /// Messages sent mid-turn wait for it in a queue until they run or steer it.
    fn send(
        &mut self,
        text: &str,
        images: &[ChatImage],
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        if self.restoring_selection() {
            return Err("Claude is restoring the saved model selection".into());
        }
        let message = self.message(text, images);
        if self.turns > 0 {
            out.upsert(message.item.clone().with_status(QUEUED));
            self.queued.push_back(message);
        } else {
            self.begin_turn(message, out);
        }
        Ok(())
    }

    fn interrupt(&mut self, out: &mut ProviderOutput) {
        self.request_interrupt(out);
    }

    fn add_context(&mut self, context: String) {
        self.context.push(context);
    }

    /// Claude cannot add to a running turn: it is interrupted and the message runs once Claude
    /// confirms the turn ended.
    fn steer(&mut self, text: &str, out: &mut ProviderOutput) -> Result<(), String> {
        let message = self.message(text, &[]);
        if self.turns > 0 {
            self.queue_steer(message, out);
        } else {
            self.begin_turn(message, out);
        }
        Ok(())
    }

    fn steer_queued(&mut self, item_id: &str, out: &mut ProviderOutput) -> Result<(), String> {
        let message = self.take_queued(item_id)?;
        self.queue_steer(message, out);
        Ok(())
    }

    fn unqueue(&mut self, item_id: &str, out: &mut ProviderOutput) -> Result<(), String> {
        let removed = self.take_queued(item_id)?;
        self.context.splice(0..0, removed.context);
        out.event(ChatEvent::Remove { id: item_id.into() });
        Ok(())
    }

    fn hold_queued(&mut self, item_id: &str, _out: &mut ProviderOutput) -> Result<String, String> {
        let index = self.queued_index(item_id)?;
        let message = &mut self.queued[index];
        message.held = true;
        Ok(message.text.clone())
    }

    fn release_queued(
        &mut self,
        item_id: &str,
        edit: &QueuedEdit,
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        let index = self.queued_index(item_id)?;
        let message = &mut self.queued[index];
        message.held = false;
        if let Some(text) = &edit.text {
            message.rewrite(text);
            out.upsert(message.item.clone().with_status(QUEUED));
        }
        if self.turns == 0 {
            self.begin_next_turn(false, out);
        } else if edit.steer {
            self.steer_queued(item_id, out)?;
        }
        Ok(())
    }

    fn configure(&mut self, setting: &ChatSetting, out: &mut ProviderOutput) -> Result<(), String> {
        if matches!(setting, ChatSetting::Model(_) | ChatSetting::Effort(_))
            && self.restoring_selection()
        {
            return Err("Claude is restoring the saved model selection".into());
        }
        match setting {
            ChatSetting::Hooks | ChatSetting::Hook(_) => {
                return Err("Hook management is only available for Codex".into());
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
                return Err("Claude reconnects MCP servers one at a time".into());
            }
            ChatSetting::Model(model) => {
                self.control(
                    out,
                    Control::Select(StartKind::Model, model.clone()),
                    json!({ "subtype": "set_model", "model": model }),
                );
            }
            ChatSetting::Effort(effort) => {
                self.control(
                    out,
                    Control::Select(StartKind::Effort, effort.clone()),
                    json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": effort } }),
                );
            }
            ChatSetting::Mode(mode) => {
                if !self.controls.modes.iter().any(|m| &m.id == mode) {
                    return Err(format!("Unknown mode: {mode}"));
                }
                self.control(
                    out,
                    Control::Mode(mode.clone()),
                    json!({ "subtype": "set_permission_mode", "mode": mode }),
                );
            }
        }
        Ok(())
    }

    fn configuring(&self) -> bool {
        self.calls
            .values()
            .any(|call| matches!(call, Control::Select(..) | Control::Mode(_)))
    }

    fn works_between_turns(&self, now: SystemTime) -> bool {
        self.scheduled_wakes.any(now)
    }

    fn compact(
        &mut self,
        instructions: Option<&str>,
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        match instructions.map(str::trim).filter(|text| !text.is_empty()) {
            Some(instructions) => self.send(&format!("/compact {instructions}"), &[], out),
            None => self.send("/compact", &[], out),
        }
    }

    /// A Claude subscription caches prompts for an hour; with an API key it lasts 5 minutes,
    /// too short to be worth compacting for.
    fn prompt_cache_ttl(&self) -> Option<Duration> {
        self.usage.plan.as_ref().map(|_| SUBSCRIPTION_CACHE_TTL)
    }

    fn rename(&mut self, title: &str, out: &mut ProviderOutput) -> Result<(), String> {
        self.control(
            out,
            Control::Rename,
            json!({ "subtype": "rename_session", "title": title }),
        );
        Ok(())
    }

    fn refresh_usage(&mut self, out: &mut ProviderOutput) -> Result<(), String> {
        self.request_usage(out);
        self.control(
            out,
            Control::SessionCost,
            json!({ "subtype": "get_session_cost" }),
        );
        Ok(())
    }

    fn respond(
        &mut self,
        request_id: &str,
        response: &ChatResponse,
        snapshot: &ChatSnapshot,
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        let request = self
            .requests
            .get(request_id)
            .ok_or("That request is no longer pending")?;
        if request["tool_name"] == EXIT_PLAN_TOOL
            && response.decision.as_deref() == Some("allow")
            && response
                .plan
                .as_ref()
                .is_some_and(|plan| plan.trim().is_empty())
        {
            return Err("The plan cannot be empty".into());
        }
        let request = self.requests.remove(request_id).unwrap();
        let mut input = request["input"].clone();
        if request["tool_name"] == EXIT_PLAN_TOOL {
            if let Some(plan) = &response.plan {
                input["plan"] = json!(plan);
            }
        }
        let message = response
            .message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let decision = if request["tool_name"] == ASK_USER_TOOL
            && response.decision.as_deref() != Some("deny")
        {
            let answers: serde_json::Map<String, Value> = input["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|question| {
                    let text = question["question"].as_str()?;
                    let answer = response.answers.get(text)?;
                    Some((text.to_string(), json!(answer.join(", "))))
                })
                .collect();
            let mut updated = input.clone();
            updated["answers"] = Value::Object(answers);
            json!({ "behavior": "allow", "updatedInput": updated })
        } else {
            if request["tool_name"] == EXIT_PLAN_TOOL
                && response.decision.as_deref() == Some("allow")
            {
                self.controls.mode = Some("default".into());
                out.controls(&self.controls);
                if let Some(plan) = &response.plan {
                    if let Some(item) = snapshot.items.iter().rfind(|item| {
                        item.kind == ItemKind::Notice
                            && item.title.as_deref() == Some("Plan")
                            && item.text == request["input"]["plan"].as_str().unwrap_or_default()
                    }) {
                        let mut item = item.clone();
                        item.text = plan.clone();
                        out.upsert(item);
                    }
                }
            }
            match response.decision.as_deref() {
                Some("allow") => json!({ "behavior": "allow", "updatedInput": input }),
                Some("allowAlways") => json!({
                    "behavior": "allow",
                    "updatedInput": input,
                    "updatedPermissions": request["permission_suggestions"],
                }),
                Some("denyAndStop") => json!({
                    "behavior": "deny",
                    "message": message.unwrap_or("The user rejected this and stopped the turn."),
                    "interrupt": true,
                }),
                _ => {
                    json!({ "behavior": "deny", "message": message.unwrap_or("The user rejected this action.") })
                }
            }
        };
        out.write(json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": request_id, "response": decision },
        }));
        out.event(ChatEvent::Resolved {
            id: request_id.to_string(),
        });
        Ok(())
    }

    fn unattended_response(&self, default: PendingDefault) -> ChatResponse {
        let decision = match default {
            PendingDefault::Allow => "allow",
            PendingDefault::Deny => "deny",
        };
        ChatResponse {
            decision: Some(decision.into()),
            message: Some(UNANSWERED_MESSAGE.into()),
            ..Default::default()
        }
    }
}

fn permission_modes(auto: bool) -> Vec<ModeOption> {
    let mut modes = vec![
        ModeOption::new(
            "default",
            "Manual",
            "Claude asks before editing files or running commands",
        ),
        ModeOption::new(
            "acceptEdits",
            "Accept edits",
            "Claude edits files without asking; commands still ask",
        ),
        ModeOption::new(
            "plan",
            "Plan",
            "Claude explores and proposes a plan without changing files",
        ),
        ModeOption::new(
            "bypassPermissions",
            "Bypass permissions",
            "Claude runs without permission prompts",
        ),
    ];
    if auto {
        modes.push(ModeOption::new(
            "auto",
            "Auto",
            "Claude decides which actions are safe to run",
        ));
    }
    modes
}

/// The CLI's command list, with the commands the chat handles itself mapped to their UI and the
/// terminal-only ones (`system/init.terminal_slash_commands`) left out.
fn commands(list: &Value, terminal_only: &Value) -> Vec<CommandOption> {
    let hidden: Vec<&str> = terminal_only
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|name| name.trim_start_matches('/'))
        .collect();
    let mut commands = vec![
        CommandOption::new(
            "plan",
            "Switch to plan mode",
            CommandAction::Mode {
                mode: "plan".into(),
            },
        ),
        CommandOption::new(
            "status",
            "Show plan usage and limits",
            CommandAction::Status,
        ),
    ];
    for command in list.as_array().into_iter().flatten() {
        let Some(name) = command["name"].as_str() else {
            continue;
        };
        if hidden.contains(&name) || commands.iter().any(|c| c.name == name) {
            continue;
        }
        let action = match name {
            "model" => CommandAction::Model,
            "effort" => CommandAction::Effort,
            "compact" => CommandAction::Compact,
            "clear" => CommandAction::Clear,
            "usage" | "status" => CommandAction::Status,
            "mcp" => CommandAction::Mcp,
            _ => CommandAction::Insert {
                text: format!("/{name} "),
            },
        };
        let mut option = CommandOption::new(
            name,
            command["description"].as_str().unwrap_or_default(),
            action,
        );
        option.argument_hint = command["argumentHint"]
            .as_str()
            .filter(|hint| !hint.is_empty() && option.action != CommandAction::Mcp)
            .map(String::from);
        commands.push(option);
    }
    commands
}

const USAGE_WINDOWS: [(&str, &str); 4] = [
    ("five_hour", "5-hour limit"),
    ("seven_day", "Weekly limit"),
    ("seven_day_opus", "Weekly limit (Opus)"),
    ("seven_day_sonnet", "Weekly limit (Sonnet)"),
];

const LOAD_FAILURES_ID: &str = "load-failures";

/// MCP servers that failed to connect or were skipped, and plugins that failed to load, one per
/// line. Servers waiting for authentication are left out: they need a login, not a fix.
fn load_failures(init: &Value) -> String {
    let entries = |key: &str| init[key].as_array().into_iter().flatten();
    let failed_servers = entries("mcp_servers")
        .filter(|server| server["status"] == "failed")
        .filter_map(|server| server["name"].as_str())
        .map(|name| format!("MCP server {name} failed to connect"));
    let skipped_servers = entries("mcp_server_errors")
        .map(|error| didnt_load("MCP server", &error["name"], &error["message"]));
    let plugins = entries("plugin_errors")
        .map(|error| didnt_load("Plugin", &error["plugin"], &error["message"]));
    failed_servers
        .chain(skipped_servers)
        .chain(plugins)
        .collect::<Vec<_>>()
        .join("\n")
}

fn didnt_load(kind: &str, name: &Value, message: &Value) -> String {
    let name = name.as_str().unwrap_or_default();
    let message = message.as_str().unwrap_or_default();
    format!("{kind} {name} didn't load: {message}")
}

fn api_retry(message: &Value) -> ApiRetry {
    ApiRetry {
        attempt: message["attempt"].as_u64(),
        max_retries: message["max_retries"].as_u64(),
        reason: message["error"]
            .as_str()
            .filter(|error| *error != "unknown")
            .map(|error| error.replace('_', " ")),
    }
}

/// When the usage limit that refused a request renews, from the `rate_limit_info` reporting it.
/// Why Claude Code's service refused the turn, from the `error` of the message it ends with.
fn refusal(error: &Value) -> Option<BlockKind> {
    match error.as_str()? {
        "authentication_failed" | "oauth_org_not_allowed" => Some(BlockKind::SignedOut),
        "rate_limit" | "billing_error" => Some(BlockKind::UsageLimit),
        _ => None,
    }
}

/// Claude Code asks its service about a model it does not list, which refuses that check like a turn.
fn unchecked_model(message: &str) -> Option<BlockKind> {
    let message = message.to_lowercase();
    let says = |phrases: &[&str]| phrases.iter().any(|phrase| message.contains(phrase));
    if says(&["authentication"]) {
        Some(BlockKind::SignedOut)
    } else if says(&["rate_limit", "rate limit", "usage limit"]) {
        Some(BlockKind::UsageLimit)
    } else {
        None
    }
}

fn rejected_until(info: &Value) -> Option<i64> {
    match info["status"].as_str() {
        Some("rejected") => info["resetsAt"].as_i64(),
        _ => None,
    }
}

pub(crate) fn usage_windows(rate_limits: &Value) -> Vec<UsageWindow> {
    USAGE_WINDOWS
        .iter()
        .filter_map(|(id, label)| {
            let window = &rate_limits[*id];
            Some(UsageWindow {
                id: id.to_string(),
                label: label.to_string(),
                used_percent: window["utilization"].as_f64()?,
                resets_at: window["resets_at"].as_str().and_then(unix_seconds),
            })
        })
        .collect()
}

/// Seconds since the epoch for an RFC 3339 timestamp such as `2026-09-30T23:10:00.39+00:00`.
pub(crate) fn unix_seconds(timestamp: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| timestamp.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let zone = timestamp
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match zone {
        "Z" | "" => 0,
        _ => {
            let sign = if zone.starts_with('-') { -1 } else { 1 };
            let hours = zone.get(1..3)?.parse::<i64>().ok()?;
            let minutes = zone.get(4..6)?.parse::<i64>().ok()?;
            sign * (hours * 3600 + minutes * 60)
        }
    };
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * m + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

fn asked_questions(input: &Value) -> Vec<AskedQuestion> {
    input["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|question| AskedQuestion {
            header: question["header"].as_str().unwrap_or_default().to_string(),
            question: question["question"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            answer: None,
        })
        .collect()
}

fn map_question(question: &Value) -> Question {
    let text = question["question"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    Question {
        id: text.clone(),
        header: question["header"].as_str().unwrap_or_default().to_string(),
        question: text,
        options: question["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|option| QuestionOption {
                label: option["label"].as_str().unwrap_or_default().to_string(),
                description: option["description"].as_str().map(String::from),
            })
            .collect(),
        allow_other: true,
        multi_select: question["multiSelect"] == true,
        secret: false,
    }
}

/// Claude Code writes one `assistant` line per content block, all sharing the message id, while
/// stream events number blocks across the whole message. Counting blocks per message id gives
/// both the same item ids.
#[derive(Default)]
struct BlockCounts(HashMap<String, usize>);

impl BlockCounts {
    fn items(&mut self, message: &Value) -> Vec<ChatItem> {
        let id = message["id"].as_str().unwrap_or_default();
        let count = self.0.entry(id.to_string()).or_default();
        let mut items = Vec::new();
        for block in message["content"].as_array().into_iter().flatten() {
            if let Some(item) = assistant_block(id, *count, block) {
                items.push(item);
            }
            *count += 1;
        }
        items
    }
}

fn tool_file_path(input: &Value) -> Option<&str> {
    input["file_path"]
        .as_str()
        .or_else(|| input["notebook_path"].as_str())
}

fn tool_summary(tool: &str, input: &Value) -> Option<String> {
    let field = |key: &str| input[key].as_str().map(String::from);
    match tool {
        "Bash" => field("command").map(|command| format!("$ {command}")),
        "Write" => field("file_path").map(|path| {
            format!(
                "{path}\n\n{}",
                input["content"].as_str().unwrap_or_default()
            )
        }),
        "Edit" => field("file_path").map(|path| {
            format!(
                "{path}\n\n{}",
                edit_diff(
                    input["old_string"].as_str().unwrap_or_default(),
                    input["new_string"].as_str().unwrap_or_default()
                )
            )
        }),
        "Read" | "NotebookEdit" => tool_file_path(input).map(String::from),
        "Glob" | "Grep" => field("pattern"),
        "WebFetch" => field("url"),
        "WebSearch" => field("query"),
        _ => (!input.is_null()).then(|| serde_json::to_string_pretty(input).unwrap_or_default()),
    }
}

fn edit_diff(old: &str, new: &str) -> String {
    let removed = old.lines().map(|line| format!("-{line}"));
    let added = new.lines().map(|line| format!("+{line}"));
    removed.chain(added).collect::<Vec<_>>().join("\n")
}

fn assistant_block(message_id: &str, index: usize, block: &Value) -> Option<ChatItem> {
    let id = format!("{message_id}:{index}");
    Some(match block["type"].as_str()? {
        "text" => ChatItem::new(
            id,
            ItemKind::Assistant,
            block["text"].as_str().unwrap_or_default(),
        ),
        "thinking" => ChatItem::new(
            id,
            ItemKind::Reasoning,
            block["thinking"].as_str().unwrap_or_default(),
        )
        .with_status("completed"),
        "tool_use" if block["name"] == TODO_TOOL => return None,
        "tool_use" if block["name"] == EXIT_PLAN_TOOL => ChatItem::new(
            block["id"].as_str()?,
            ItemKind::Notice,
            block["input"]["plan"].as_str().unwrap_or_default(),
        )
        .titled("Plan"),
        "tool_use" if block["name"] == ASK_USER_TOOL => {
            let mut item = ChatItem::new(block["id"].as_str()?, ItemKind::Question, "")
                .with_status("inProgress");
            item.questions = asked_questions(&block["input"]);
            item
        }
        "tool_use" if AGENT_TOOLS.iter().any(|tool| block["name"] == *tool) => {
            let input = &block["input"];
            let title = input["description"]
                .as_str()
                .or(input["subagent_type"].as_str())
                .unwrap_or("Subagent");
            ChatItem::new(block["id"].as_str()?, ItemKind::Agent, "")
                .titled(title)
                .with_detail(input["prompt"].as_str().map(String::from))
                .with_status("inProgress")
        }
        "tool_use" => {
            let tool = block["name"].as_str().unwrap_or("tool");
            let input = &block["input"];
            let kind = match tool {
                "Bash" => ItemKind::Command,
                "Write" | "Edit" | "NotebookEdit" => ItemKind::FileChange,
                _ => ItemKind::Tool,
            };
            let title = match kind {
                ItemKind::Command => input["command"].as_str().unwrap_or(tool).to_string(),
                ItemKind::FileChange => {
                    format!("{tool} {}", input["file_path"].as_str().unwrap_or_default())
                }
                _ => tool.to_string(),
            };
            let mut item = ChatItem::new(block["id"].as_str()?, kind, "")
                .titled(title)
                .with_detail(tool_summary(tool, input))
                .with_status("inProgress");
            if matches!(tool, "Read" | "NotebookRead") {
                item.read_path = tool_file_path(input)
                    .filter(|path| !path.is_empty())
                    .map(String::from);
            }
            item
        }
        _ => return None,
    })
}

/// `launch` is the message's `tool_use_result`; a subagent launched in the background keeps
/// running after its tool call returns and reports through a task notification.
/// Tool calls `dontAsk` denied during the turn, listed by its `result` message.
fn permission_denials(result: &Value) -> Vec<PermissionDenial> {
    result["permission_denials"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|denial| {
            Some(PermissionDenial {
                tool_use_id: denial["tool_use_id"].as_str()?.to_string(),
                tool: denial["tool_name"].as_str()?.to_string(),
                input: denial["tool_input"].clone(),
            })
        })
        .collect()
}

fn tool_result(block: &Value, launch: &Value, snapshot: &ChatSnapshot) -> Option<ChatItem> {
    let id = block["tool_use_id"].as_str()?;
    let mut item = snapshot.item(id)?.clone();
    let output = match &block["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    let failed = block["is_error"] == true;
    if item.kind == ItemKind::Agent {
        let in_background = launch["isAsync"] == true || launch["status"] == "async_launched";
        if in_background && !failed {
            return None;
        }
        return finished_agent(
            snapshot,
            id,
            if failed { "failed" } else { "completed" },
            output.trim(),
        );
    }
    item.status = Some(if failed { "failed" } else { "completed" }.into());
    if item.kind == ItemKind::Question {
        let answers = &launch["answers"];
        for question in &mut item.questions {
            question.answer = answers[question.question.as_str()]
                .as_str()
                .map(String::from);
        }
        if failed {
            item.text = output.trim().to_string();
        }
        return Some(item);
    }
    if item.kind == ItemKind::Command || failed {
        item.detail = Some(match item.detail.take() {
            Some(input) if !output.is_empty() => format!("{input}\n\n{output}"),
            Some(input) => input,
            None => output,
        });
    }
    if item.kind == ItemKind::Command {
        return Some(item.with_subagent_launch());
    }
    Some(item)
}

fn finished_agent(
    snapshot: &ChatSnapshot,
    id: &str,
    status: &str,
    report: &str,
) -> Option<ChatItem> {
    let mut item = snapshot
        .item(id)
        .filter(|item| item.kind == ItemKind::Agent)?
        .clone();
    item.status = Some(
        match status {
            "completed" | "failed" => status,
            _ => "stopped",
        }
        .into(),
    );
    if !report.is_empty() {
        item.text = report.to_string();
    }
    Some(item)
}

/// A background subagent's end as the transcript records it: `<task-notification>` tags naming
/// the task (and, on newer versions, its tool call).
struct TaskNotification<'a> {
    task: Option<&'a str>,
    call: Option<&'a str>,
    status: &'a str,
    report: &'a str,
}

fn task_notification(text: &str) -> Option<TaskNotification<'_>> {
    let body = text.trim_start().strip_prefix("<task-notification>")?;
    let tag = |name: &str| tag_text(body, name);
    Some(TaskNotification {
        task: tag("task-id"),
        call: tag("tool-use-id"),
        status: tag("status").unwrap_or_default(),
        report: tag("result").or_else(|| tag("summary")).unwrap_or_default(),
    })
}

fn tag_text<'a>(body: &'a str, name: &str) -> Option<&'a str> {
    let start = body.find(&format!("<{name}>"))? + name.len() + 2;
    let end = body[start..].find(&format!("</{name}>"))? + start;
    Some(body[start..end].trim())
}

fn is_compact_command(text: &str) -> bool {
    text.strip_prefix("/compact")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

fn compaction_notice(id: &str) -> ChatItem {
    ChatItem::new(id, ItemKind::Notice, "Context compacted")
}

/// The prompt a user typed to run a skill or custom slash command, as the transcript records it.
/// Built-in commands such as `/clear` start with `<command-name>` and stay hidden.
fn slash_command_prompt(text: &str) -> Option<String> {
    if !text.starts_with("<command-message>") {
        return None;
    }
    let name = tag_text(text, "command-name")?;
    Some(match tag_text(text, "command-args") {
        Some(args) if !args.is_empty() => format!("{name} {args}"),
        _ => name.to_string(),
    })
}

/// Where Claude Code keeps a session's transcript: `~/.claude/projects/<cwd with non-alphanumerics
/// replaced by '-'>/<session>.jsonl`. Falls back to scanning when the encoding changes.
fn project_dir(home: &Path, cwd: &str) -> PathBuf {
    let encoded: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    home.join(".claude").join("projects").join(encoded)
}

fn transcript_cwd(dir: &Path) -> Option<String> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .find_map(|path| {
            let file = fs::File::open(path).ok()?;
            std::io::BufRead::lines(std::io::BufReader::new(file))
                .map_while(Result::ok)
                .find_map(|line| {
                    serde_json::from_str::<Value>(&line).ok()?["cwd"]
                        .as_str()
                        .map(String::from)
                })
        })
}

/// Claude shortens long or non-ASCII project names, so an unmatched encoding falls back to the
/// project whose transcripts record this cwd.
fn resolve_project_dir(home: &Path, cwd: &str) -> Option<PathBuf> {
    let direct = project_dir(home, cwd);
    if direct.is_dir() {
        return Some(direct);
    }
    let canonical = |path: &str| fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let wanted = canonical(cwd);
    fs::read_dir(home.join(".claude").join("projects"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| dir.is_dir())
        .find(|dir| transcript_cwd(dir).is_some_and(|found| canonical(&found) == wanted))
}

pub fn projects_dir(home: Option<&Path>, cwd: &str) -> Option<PathBuf> {
    home.and_then(|home| resolve_project_dir(home, cwd))
}

fn session_file(home: &Path, cwd: &str, session_id: &str) -> Option<PathBuf> {
    let projects = home.join(".claude").join("projects");
    let direct = project_dir(home, cwd).join(format!("{session_id}.jsonl"));
    if direct.is_file() {
        return Some(direct);
    }
    fs::read_dir(&projects)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(format!("{session_id}.jsonl")))
        .find(|path| path.is_file())
}

pub fn session_exists(home: Option<&Path>, cwd: &str, session_id: &str) -> bool {
    home.and_then(|home| session_file(home, cwd, session_id))
        .is_some()
}

pub(crate) fn scheduled_wakes(home: Option<&Path>, cwd: &str, session_id: &str) -> ScheduledWakes {
    let transcript = home
        .and_then(|home| session_file(home, cwd, session_id))
        .and_then(|path| fs::read_to_string(path).ok());
    ScheduledWakes::restored(&transcript.unwrap_or_default())
}

pub fn history(home: Option<&Path>, cwd: &str, session_id: &str) -> Vec<ChatItem> {
    let Some(path) = home.and_then(|home| session_file(home, cwd, session_id)) else {
        return Vec::new();
    };
    let subagents = subagent_transcripts(&path);
    parse_session(&fs::read_to_string(&path).unwrap_or_default(), &subagents)
}

/// Subagent transcripts live beside the session's, in `<session>/subagents/agent-<id>.jsonl`,
/// each with a `.meta.json` naming the Agent tool call that launched it. Returns
/// `(tool call id, transcript)` pairs.
fn subagent_transcripts(session: &Path) -> Vec<(String, String)> {
    let Ok(entries) = fs::read_dir(session.with_extension("").join("subagents")) else {
        return Vec::new();
    };
    let mut transcripts: Vec<(String, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.path();
            let stem = meta.file_name()?.to_str()?.strip_suffix(".meta.json")?;
            let meta: Value = serde_json::from_str(&fs::read_to_string(&meta).ok()?).ok()?;
            let call = meta["toolUseId"].as_str()?.to_string();
            let transcript =
                fs::read_to_string(entry.path().with_file_name(format!("{stem}.jsonl"))).ok()?;
            Some((call, transcript))
        })
        .collect();
    transcripts.sort();
    transcripts
}

/// The main conversation followed by each subagent's steps, tagged with their run's tool call.
/// Runs that never reported back ended with the process that started them.
fn parse_session(main: &str, subagents: &[(String, String)]) -> Vec<ChatItem> {
    let mut items = parse_history(main);
    for (call, transcript) in subagents {
        items.extend(visible(parse_transcript(transcript, Some(call))));
    }
    let orphaned: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.parent
                .as_deref()
                .is_some_and(|parent| !is_agent_run(&items, parent))
        })
        .map(|(index, _)| index)
        .collect();
    for index in orphaned {
        items[index].parent = None;
    }
    for item in &mut items {
        if matches!(item.kind, ItemKind::Agent | ItemKind::Question)
            && item.status.as_deref() == Some("inProgress")
        {
            item.status = Some("stopped".into());
        }
    }
    items
}

/// Steps only nest under Agent calls; forked skills also report a `parent_tool_use_id` (their
/// Skill call or a `forked-command-` id) and stay in the main conversation as before.
fn is_agent_run(items: &[ChatItem], id: &str) -> bool {
    items
        .iter()
        .any(|item| item.id == id && item.kind == ItemKind::Agent)
}

pub fn fork_point(
    home: Option<&Path>,
    cwd: &str,
    session_id: &str,
    item_id: &str,
) -> Result<(Option<String>, Vec<ChatItem>), String> {
    let path = home
        .and_then(|home| session_file(home, cwd, session_id))
        .ok_or("Conversation transcript is unavailable")?;
    fork_point_in(
        &fs::read_to_string(path).map_err(|e| e.to_string())?,
        item_id,
    )
}

fn fork_point_in(text: &str, item_id: &str) -> Result<(Option<String>, Vec<ChatItem>), String> {
    let history = parse_history(text);
    let index = history
        .iter()
        .position(|item| item.id == item_id && item.kind == ItemKind::User)
        .ok_or("This message is no longer in the conversation")?;
    let target = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|entry| entry["uuid"] == item_id)
        .ok_or("Unknown message")?;
    let parent = target["parentUuid"].as_str().map(String::from);
    if index > 0 && parent.is_none() {
        return Err("This transcript has no safe fork point".into());
    }
    Ok((parent, history[..index].to_vec()))
}

fn parse_history(text: &str) -> Vec<ChatItem> {
    visible(parse_transcript(text, None))
}

fn visible(items: Vec<ChatItem>) -> Vec<ChatItem> {
    items
        .into_iter()
        .filter(|item| !(item.kind == ItemKind::Assistant && item.text.is_empty()))
        .collect()
}

/// A subagent's transcript (`parent` is the tool call that launched it) is all sidechain, and
/// its user messages are the prompts and reports the parent already shows.
fn parse_transcript(text: &str, parent: Option<&str>) -> Vec<ChatItem> {
    let mut snapshot = ChatSnapshot::new(0);
    let mut counts = BlockCounts::default();
    let mut agent_calls = HashMap::new();
    let mut reports = HashMap::new();
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        record_handback(&mut snapshot, &agent_calls, &mut reports, &entry["origin"]);
        if (parent.is_none() && entry["isSidechain"] == true)
            || entry["isMeta"] == true
            || entry["isCompactSummary"] == true
        {
            continue;
        }
        let message = &entry["message"];
        let launch = &entry["toolUseResult"];
        match entry["type"].as_str() {
            Some("user") => match &message["content"] {
                Value::String(text) if parent.is_none() && text.starts_with('<') => {
                    match slash_command_prompt(text) {
                        Some(prompt) => snapshot.apply(&ChatEvent::Upsert {
                            item: transcript_user_item(
                                entry["uuid"].as_str().unwrap_or_default(),
                                &prompt,
                            ),
                        }),
                        None => finish_notified_agent(&mut snapshot, &agent_calls, &reports, text),
                    }
                }
                Value::String(text) if parent.is_none() => snapshot.apply(&ChatEvent::Upsert {
                    item: transcript_user_item(entry["uuid"].as_str().unwrap_or_default(), text),
                }),
                Value::Array(blocks) => {
                    let steered = blocks.iter().any(|block| {
                        block["text"]
                            .as_str()
                            .is_some_and(|text| text.starts_with(STEER_TAG))
                    });
                    for (index, block) in blocks.iter().enumerate() {
                        match block["type"].as_str() {
                            Some("tool_result") => {
                                if let (Some(task), Some(call)) =
                                    (launch["agentId"].as_str(), block["tool_use_id"].as_str())
                                {
                                    agent_calls.insert(task.to_string(), call.to_string());
                                }
                                if let Some(mut item) = tool_result(block, launch, &snapshot) {
                                    let report = launch["agentId"]
                                        .as_str()
                                        .and_then(|task| reports.get(task));
                                    if let (ItemKind::Agent, Some(report)) = (item.kind, report) {
                                        item.text = report.clone();
                                    }
                                    snapshot.apply(&ChatEvent::Upsert { item });
                                }
                            }
                            Some("text") if parent.is_none() => {
                                let text = block["text"].as_str().unwrap_or_default();
                                let uuid = entry["uuid"].as_str().unwrap_or_default();
                                if let Some(item) =
                                    shell::from_context(format!("{uuid}-shell-{index}"), text)
                                {
                                    snapshot.apply(&ChatEvent::Upsert { item });
                                } else if !text.starts_with('<') {
                                    let mut item = transcript_user_item(
                                        entry["uuid"].as_str().unwrap_or_default(),
                                        text,
                                    );
                                    if steered {
                                        item.status = Some(STEERED.into());
                                    }
                                    snapshot.apply(&ChatEvent::Upsert { item });
                                }
                            }
                            _ => {}
                        }
                    }
                    if parent.is_none() {
                        let uuid = entry["uuid"].as_str().unwrap_or_default();
                        attach_transcript_images(&mut snapshot, uuid, blocks);
                    }
                }
                _ => {}
            },
            Some("assistant") => {
                for item in counts.items(message) {
                    snapshot.apply(&ChatEvent::Upsert {
                        item: item.with_parent(parent),
                    });
                }
            }
            Some("system") if parent.is_none() && entry["subtype"] == "compact_boundary" => {
                snapshot.apply(&ChatEvent::Upsert {
                    item: compaction_notice(entry["uuid"].as_str().unwrap_or_default()),
                })
            }
            Some("attachment") if entry["attachment"]["type"] == "queued_command" => {
                if let Some(prompt) = entry["attachment"]["prompt"].as_str() {
                    finish_notified_agent(&mut snapshot, &agent_calls, &reports, prompt);
                }
            }
            _ => {}
        }
    }
    snapshot.items
}

/// A subagent's final report, sent back as a hidden message whose `origin` names the task. It
/// can arrive before or after the tool result or notification that ends the run.
fn record_handback(
    snapshot: &mut ChatSnapshot,
    agent_calls: &HashMap<String, String>,
    reports: &mut HashMap<String, String>,
    origin: &Value,
) {
    let (true, Some(task), Some(report)) = (
        origin["handback"] == true,
        origin["senderTaskId"].as_str(),
        origin["handbackReportText"].as_str(),
    ) else {
        return;
    };
    reports.insert(task.to_string(), report.to_string());
    let finished = agent_calls
        .get(task)
        .and_then(|call| snapshot.item(call))
        .filter(|item| item.kind == ItemKind::Agent && item.status.as_deref() != Some("inProgress"))
        .cloned();
    if let Some(mut item) = finished {
        item.text = report.to_string();
        snapshot.apply(&ChatEvent::Upsert { item });
    }
}

/// Notifications that arrive mid-turn are recorded as queued commands, otherwise as user
/// messages; both carry the same tags. A subagent that hands its report back separately leaves
/// only a pointer to it in the notification, so `reports` (by task id) takes precedence.
fn finish_notified_agent(
    snapshot: &mut ChatSnapshot,
    agent_calls: &HashMap<String, String>,
    reports: &HashMap<String, String>,
    text: &str,
) {
    let Some(notification) = task_notification(text) else {
        return;
    };
    let call = notification
        .call
        .or_else(|| agent_calls.get(notification.task?).map(String::as_str));
    let report = notification
        .task
        .and_then(|task| reports.get(task))
        .map_or(notification.report, String::as_str);
    let finished = call.and_then(|id| finished_agent(snapshot, id, notification.status, report));
    if let Some(item) = finished {
        snapshot.apply(&ChatEvent::Upsert { item });
    }
}

/// The transcript keeps each image a user message sent, so a purged copy is saved again.
fn attach_transcript_images(snapshot: &mut ChatSnapshot, id: &str, blocks: &[Value]) {
    let images: Vec<ChatImage> = blocks
        .iter()
        .filter(|block| block["type"] == "image")
        .map(|block| ChatImage {
            media_type: block["source"]["media_type"]
                .as_str()
                .unwrap_or_default()
                .into(),
            data: block["source"]["data"].as_str().unwrap_or_default().into(),
        })
        .collect();
    if images.is_empty() {
        return;
    }
    let saved = sent_images::store_all(&images);
    let item = snapshot
        .item(id)
        .filter(|item| item.kind == ItemKind::User)
        .cloned()
        .unwrap_or_else(|| ChatItem::new(id, ItemKind::User, ""));
    let text = user_display_text(&item.text, images.len() - saved.len());
    let item = ChatItem { text, ..item }.with_images(&saved);
    snapshot.apply(&ChatEvent::Upsert { item });
}

/// A user message, or the note Claude Code leaves where a turn was interrupted.
fn transcript_user_item(id: &str, text: &str) -> ChatItem {
    if text.starts_with(INTERRUPT_MARKER) {
        ChatItem::interrupted(id)
    } else {
        ChatItem::new(id, ItemKind::User, text)
    }
}

/// `total_cost_usd` adds up the whole session; each model's usage since the last result is this
/// turn's alone.
fn turn_cost(result: &Value) -> Option<f64> {
    let models = result["model_usage_since_last_result"].as_object()?;
    let costs: Vec<f64> = models
        .values()
        .filter_map(|usage| usage["costUSD"].as_f64())
        .collect();
    (!costs.is_empty()).then(|| costs.iter().sum())
}

fn sum_reported<T: std::ops::Add<Output = T>>(earlier: Option<T>, later: Option<T>) -> Option<T> {
    earlier.into_iter().chain(later).reduce(T::add)
}

/// Claude ends a turn it was interrupted in with an error result that only carries its own
/// diagnostic; the turn was stopped, not failed.
fn interrupted_result(result: &Value) -> bool {
    matches!(
        result["terminal_reason"].as_str(),
        Some("aborted_streaming" | "aborted_tools")
    )
}

/// Claude also flags a finished turn as an error when auto mode could not check some of its
/// actions; `result` then repeats the final reply instead of describing a failure.
fn finished_with_unchecked_actions(result: &Value) -> bool {
    let unchecked = result["permission_denials"]
        .as_array()
        .is_some_and(|denials| {
            denials
                .iter()
                .any(|denial| !denial["auto_mode_unchecked"].is_null())
        });
    unchecked
        && result["subtype"] == "success"
        && matches!(result["terminal_reason"].as_str(), None | Some("completed"))
        && result["api_error_status"].is_null()
        && result["api_error"].is_null()
}

/// Context goes in its own leading block; transcripts hide blocks that start with `<`.
fn with_context(context: String, content: Value) -> Value {
    let rest = match content {
        Value::Array(rest) => rest,
        text => vec![json!({ "type": "text", "text": text })],
    };
    Value::Array([vec![json!({ "type": "text", "text": context })], rest].concat())
}

fn user_content(text: &str, images: &[ChatImage]) -> Value {
    if images.is_empty() {
        return json!(text);
    }
    let mut blocks: Vec<Value> = images
        .iter()
        .map(|image| {
            json!({
                "type": "image",
                "source": { "type": "base64", "media_type": image.media_type, "data": image.data },
            })
        })
        .collect();
    if !text.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    Value::Array(blocks)
}

/// A session held to a JSON schema ends its turn with a structured result instead of a message;
/// it becomes the turn's final reply so readers find it where they find any other.
fn structured_reply(result: &Value) -> Option<ChatItem> {
    let output = result
        .get("structured_output")
        .filter(|output| !output.is_null())?;
    let id = format!("structured-{}", uuid::Uuid::new_v4());
    Some(ChatItem::new(id, ItemKind::Assistant, output.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start_with_selection(
        mut provider: ClaudeProvider,
        effort: Option<&str>,
    ) -> (ClaudeProvider, ChatSnapshot) {
        provider.restore_selection(ModelSelection {
            model: Some("sonnet".into()),
            effort: effort.map(String::from),
        });
        let mut out = ProviderOutput::default();
        provider.start(&mut out);
        let mut snapshot = ChatSnapshot::new(1);
        for event in &out.events {
            snapshot.apply(event);
        }
        assert_eq!(snapshot.status, ChatStatus::Starting);
        assert_eq!(written(&out).len(), 1);
        (provider, snapshot)
    }

    fn confirm_startup_control(
        provider: &mut ClaudeProvider,
        snapshot: &mut ChatSnapshot,
        request_id: &str,
        response: Value,
    ) -> ProviderOutput {
        feed(
            provider,
            snapshot,
            json!({ "type": "control_response", "response": {
                "subtype": "success", "request_id": request_id, "response": response,
            } }),
        )
    }

    #[test]
    fn restored_selection_is_applied_before_claude_accepts_a_message() {
        let (mut provider, mut snapshot) =
            start_with_selection(ClaudeProvider::new("session".into()), Some("low"));
        let mut message = ProviderOutput::default();
        assert!(provider.send("First message", &[], &mut message).is_err());
        let model = confirm_startup_control(&mut provider, &mut snapshot, "wm-1", json!({}));
        assert_eq!(
            written(&model)[0]["request"],
            json!({ "subtype": "set_model", "model": "sonnet" })
        );
        assert!(provider
            .configure(&ChatSetting::Model("opus".into()), &mut message)
            .is_err());
        let effort = confirm_startup_control(&mut provider, &mut snapshot, "wm-2", json!({}));
        assert_eq!(
            written(&effort)[0]["request"],
            json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "low" } })
        );
        assert!(provider.send("First message", &[], &mut message).is_err());
        assert_eq!(snapshot.status, ChatStatus::Starting);

        let settings = confirm_startup_control(&mut provider, &mut snapshot, "wm-3", json!({}));
        assert_eq!(written(&settings)[0]["request"]["subtype"], "get_settings");
        assert_eq!(snapshot.status, ChatStatus::Idle);
        assert_eq!(snapshot.controls.model.as_deref(), Some("sonnet"));
        assert_eq!(snapshot.controls.effort.as_deref(), Some("low"));

        provider.send("First message", &[], &mut message).unwrap();
        assert_eq!(written(&message)[0]["type"], "user");
        confirm_startup_control(
            &mut provider,
            &mut snapshot,
            "wm-4",
            json!({ "effective": { "model": "opus" }, "applied": { "effort": "high" } }),
        );
        assert_eq!(snapshot.controls.model.as_deref(), Some("sonnet"));
        assert_eq!(snapshot.controls.effort.as_deref(), Some("low"));
    }

    #[test]
    fn a_fork_with_only_a_saved_model_reads_that_models_default_effort() {
        let (mut provider, mut snapshot) =
            start_with_selection(ClaudeProvider::new("session".into()).forking(), None);
        let initialized = confirm_startup_control(&mut provider, &mut snapshot, "wm-1", json!({}));
        assert!(initialized.history_result.is_none());
        let restored = confirm_startup_control(&mut provider, &mut snapshot, "wm-2", json!({}));
        assert_eq!(restored.history_result, Some(Ok(())));
        assert_eq!(written(&restored)[0]["request"]["subtype"], "get_settings");

        confirm_startup_control(
            &mut provider,
            &mut snapshot,
            "wm-3",
            json!({ "effective": { "model": "sonnet" }, "applied": { "effort": "medium" } }),
        );
        assert_eq!(snapshot.controls.model.as_deref(), Some("sonnet"));
        assert_eq!(snapshot.controls.effort.as_deref(), Some("medium"));
    }

    #[test]
    fn a_rejected_saved_model_falls_back_to_claudes_effective_selection() {
        let (mut provider, mut snapshot) =
            start_with_selection(ClaudeProvider::new("session".into()), Some("low"));
        confirm_startup_control(&mut provider, &mut snapshot, "wm-1", json!({}));
        let rejected = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_response", "response": {
                "subtype": "error", "request_id": "wm-2", "error": "Model switch rejected",
            } }),
        );
        assert_eq!(snapshot.status, ChatStatus::Idle);
        assert_eq!(snapshot.items.last().unwrap().text, "Model switch rejected");
        assert_eq!(written(&rejected)[0]["request"]["subtype"], "get_settings");

        confirm_startup_control(
            &mut provider,
            &mut snapshot,
            "wm-3",
            json!({ "effective": { "model": "opus" }, "applied": { "effort": "high" } }),
        );
        assert_eq!(snapshot.controls.model.as_deref(), Some("opus"));
        assert_eq!(snapshot.controls.effort.as_deref(), Some("high"));
    }

    #[test]
    fn initialization_failure_does_not_leave_a_saved_selection_waiting() {
        let (mut provider, mut snapshot) =
            start_with_selection(ClaudeProvider::new("session".into()), Some("low"));
        let rejected = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_response", "response": {
                "subtype": "error", "request_id": "wm-1", "error": "Initialize rejected",
            } }),
        );
        assert_eq!(snapshot.status, ChatStatus::Idle);
        assert_eq!(written(&rejected)[0]["request"]["subtype"], "get_settings");
    }

    fn start_requiring(
        restored: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> (ClaudeProvider, ChatSnapshot) {
        let selection = |model: Option<&str>, effort: Option<&str>| ModelSelection {
            model: model.map(String::from),
            effort: effort.map(String::from),
        };
        let mut provider = ClaudeProvider::new("session".into());
        provider.restore_selection(selection(restored, None));
        provider.require_selection(selection(model, effort));
        provider.start(&mut ProviderOutput::default());
        let mut snapshot = ChatSnapshot::new(1);
        snapshot.status = ChatStatus::Starting;
        (provider, snapshot)
    }

    fn reject(
        provider: &mut ClaudeProvider,
        snapshot: &mut ChatSnapshot,
        request_id: &str,
        error: &str,
    ) -> ProviderOutput {
        let response = json!({ "subtype": "error", "request_id": request_id, "error": error });
        feed(
            provider,
            snapshot,
            json!({ "type": "control_response", "response": response }),
        )
    }

    fn refused_conversation(resumed: bool) -> Option<String> {
        let mut provider = ClaudeProvider::new("session".into()).resuming(resumed);
        provider.require_selection(ModelSelection {
            model: Some("huge".into()),
            effort: None,
        });
        let mut started = ProviderOutput::default();
        provider.start(&mut started);
        let mut snapshot = ChatSnapshot::new(1);
        confirm_startup_control(&mut provider, &mut snapshot, "wm-1", json!({}));
        let refused = reject(&mut provider, &mut snapshot, "wm-2", "Model not found");
        started.conversation.or(refused.conversation)
    }

    #[test]
    fn a_session_refused_at_the_start_only_counts_a_conversation_it_resumed() {
        assert_eq!(refused_conversation(false), None);
        assert_eq!(refused_conversation(true).as_deref(), Some("session"));
    }

    #[test]
    fn a_required_effort_claude_does_not_list_for_the_model_fails_the_session() {
        let (mut provider, mut snapshot) = start_requiring(None, None, Some("huge"));
        let models = json!({ "models": [
            { "value": "default", "supportedEffortLevels": ["low", "high"] },
        ] });
        let out = confirm_startup_control(&mut provider, &mut snapshot, "wm-1", models);
        assert!(out.writes.is_empty());
        let message = "The agent could not start with the effort huge: \
                       Claude does not offer it for this model"
            .to_string();
        assert_eq!(snapshot.status, ChatStatus::Failed { message });
    }

    #[test]
    fn a_required_effort_of_a_model_without_listed_efforts_applies() {
        let (mut provider, mut snapshot) = start_requiring(None, None, Some("low"));
        let models = json!({ "models": [{ "value": "default" }] });
        let out = confirm_startup_control(&mut provider, &mut snapshot, "wm-1", models);
        assert_eq!(
            written(&out)[0]["request"]["settings"]["effortLevel"],
            "low"
        );
    }

    fn refusal_of_model(error: &str) -> (ChatStatus, Option<BlockKind>) {
        let (mut provider, mut snapshot) = start_requiring(None, Some("huge"), Some("high"));
        confirm_startup_control(&mut provider, &mut snapshot, "wm-1", json!({}));
        let out = reject(&mut provider, &mut snapshot, "wm-2", error);
        assert!(out.writes.is_empty());
        (snapshot.status, out.blocked)
    }

    #[test]
    fn a_required_model_claude_does_not_find_fails_the_session() {
        let message =
            "The agent could not start with the model huge: Model 'huge' not found".to_string();
        assert_eq!(
            refusal_of_model("Model 'huge' not found"),
            (ChatStatus::Failed { message }, None)
        );
    }

    #[test]
    fn a_required_model_claude_cannot_check_tells_why_the_service_refused() {
        let signed_out = "Unable to validate model: Could not resolve authentication method";
        assert_eq!(refusal_of_model(signed_out).1, Some(BlockKind::SignedOut));
        let limited = "Unable to validate model: rate_limit_error";
        assert_eq!(refusal_of_model(limited).1, Some(BlockKind::UsageLimit));
    }

    #[test]
    fn a_rejected_saved_model_leaves_the_required_effort() {
        let (mut provider, mut snapshot) = start_requiring(Some("gone"), None, Some("high"));
        confirm_startup_control(&mut provider, &mut snapshot, "wm-1", json!({}));
        let out = reject(&mut provider, &mut snapshot, "wm-2", "Model not found");
        assert_eq!(
            written(&out)[0]["request"]["settings"]["effortLevel"],
            "high"
        );
        confirm_startup_control(&mut provider, &mut snapshot, "wm-3", json!({}));
        assert_eq!(snapshot.status, ChatStatus::Idle);
        assert_eq!(snapshot.controls.effort.as_deref(), Some("high"));
    }

    #[test]
    fn a_failed_initialization_fails_a_session_with_a_required_selection() {
        let (mut provider, mut snapshot) = start_requiring(None, None, Some("high"));
        reject(&mut provider, &mut snapshot, "wm-1", "Initialize rejected");
        let message =
            "The agent could not start with the effort high: Initialize rejected".to_string();
        assert_eq!(snapshot.status, ChatStatus::Failed { message });
    }

    #[test]
    fn fork_points_cut_before_the_user_message_and_leave_the_original_intact() {
        let text = [
            json!({ "type": "user", "uuid": "u1", "parentUuid": null, "message": { "content": "first" } }),
            json!({ "type": "assistant", "uuid": "a1-uuid", "parentUuid": "u1", "message": { "id": "a1", "content": [{ "type": "text", "text": "answer" }] } }),
            json!({ "type": "user", "uuid": "u2", "parentUuid": "a1-uuid", "message": { "content": [{ "type": "text", "text": "second" }] } }),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let (anchor, history) = fork_point_in(&text, "u2").unwrap();
        assert_eq!(anchor.as_deref(), Some("a1-uuid"));
        assert_eq!(
            history
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            ["first", "answer"]
        );
        let (anchor, history) = fork_point_in(&text, "u1").unwrap();
        assert!(anchor.is_none());
        assert!(history.is_empty());
        assert!(fork_point_in(&text, "unknown").is_err());
        assert_eq!(parse_history(&text).len(), 3);
        let unsafe_parent = text.replace("\"parentUuid\":\"a1-uuid\"", "\"parentUuid\":null");
        assert!(fork_point_in(&unsafe_parent, "u2")
            .unwrap_err()
            .contains("safe fork point"));
    }

    #[test]
    fn a_continued_conversation_sends_its_context_once_and_hides_it_from_history() {
        let (provider, snapshot) = started();
        let mut provider = provider.continuing(Some(
            "<prior_conversation>earlier</prior_conversation>".into(),
        ));
        let mut out = ProviderOutput::default();
        provider.send("next step", &[], &mut out).unwrap();
        let first = &written(&out)[0]["message"]["content"];
        assert_eq!(
            *first,
            json!([
                { "type": "text", "text": "<prior_conversation>earlier</prior_conversation>" },
                { "type": "text", "text": "next step" },
            ])
        );
        assert!(out.events.iter().any(|event| matches!(
            event,
            ChatEvent::Upsert { item } if item.kind == ItemKind::User && item.text == "next step"
        )));
        let result = json!({ "type": "result" }).to_string();
        provider.handle_line(&result, &snapshot, &mut ProviderOutput::default());
        let mut out = ProviderOutput::default();
        provider.send("again", &[], &mut out).unwrap();
        assert_eq!(
            written(&out).last().unwrap()["message"]["content"],
            json!("again")
        );

        let transcript = json!({ "type": "user", "uuid": "u1", "message": { "content": first } });
        let history = parse_history(&transcript.to_string());
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].text, "next step");

        let image = ChatImage {
            media_type: "image/png".into(),
            data: "aGk=".into(),
        };
        let content = with_context("<ctx/>".into(), user_content("", &[image]));
        assert_eq!(content[0]["text"], "<ctx/>");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content.as_array().unwrap().len(), 2);
    }

    fn shell_row(command: &str) -> ChatItem {
        let mut row = ChatItem::new("s", ItemKind::Shell, command)
            .with_detail(Some("ok".into()))
            .with_status("completed");
        row.exit_code = Some(0);
        row
    }

    #[test]
    fn commands_the_user_ran_go_ahead_of_the_next_message_and_return_as_rows() {
        let (provider, _) = started();
        let mut provider = provider.continuing(Some("<prior_conversation/>".into()));
        let (first, second) = (shell_row("ls"), shell_row("pwd"));
        provider.add_context(shell::context(&first));
        provider.add_context(shell::context(&second));
        let mut out = ProviderOutput::default();
        provider.send("why?", &[], &mut out).unwrap();
        let content = written(&out)[0]["message"]["content"].clone();
        let texts: Vec<&str> = content
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect();
        assert_eq!(texts[0], "<prior_conversation/>");
        assert!(shell::is_context(texts[1]) && texts[1].contains("\nls\n"));
        assert!(shell::is_context(texts[2]) && texts[2].contains("\npwd\n"));
        assert_eq!(texts[3], "why?");

        let transcript = json!({ "type": "user", "uuid": "u1", "message": { "content": content } });
        let history = parse_history(&transcript.to_string());
        let kinds: Vec<(ItemKind, &str, &str)> = history
            .iter()
            .map(|item| (item.kind, item.id.as_str(), item.text.as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                (ItemKind::Shell, "u1-shell-1", "ls"),
                (ItemKind::Shell, "u1-shell-2", "pwd"),
                (ItemKind::User, "u1", "why?"),
            ]
        );
        assert_eq!(history[0].exit_code, Some(0));
    }

    #[test]
    fn a_removed_queued_message_leaves_the_commands_for_the_next() {
        let (mut provider, _) = started();
        provider
            .send("go", &[], &mut ProviderOutput::default())
            .unwrap();
        let context = shell::context(&shell_row("ls"));
        provider.add_context(context.clone());
        let mut out = ProviderOutput::default();
        provider.send("later", &[], &mut out).unwrap();
        assert!(provider.context.is_empty());
        let id = provider.queued[0].item.id.clone();
        provider.unqueue(&id, &mut out).unwrap();
        assert_eq!(provider.context, [context]);
    }

    #[test]
    fn sent_messages_use_a_persistent_uuid_for_checkpoint_and_resume() {
        let (mut provider, _) = started();
        let mut out = ProviderOutput::default();
        provider.send("hello", &[], &mut out).unwrap();
        let message: Value = serde_json::from_str(&out.writes[0]).unwrap();
        let item = out
            .events
            .iter()
            .filter_map(|event| match event {
                ChatEvent::Upsert { item } => Some(item),
                _ => None,
            })
            .collect::<Vec<_>>()[0];
        assert_eq!(message["uuid"], item.id);
        assert!(uuid::Uuid::parse_str(&item.id).is_ok());
    }

    #[test]
    fn a_fork_waits_for_initialization_and_does_not_persist_a_failed_launch() {
        let mut provider = ClaudeProvider::new("fork".into()).forking();
        let mut out = ProviderOutput::default();
        provider.start(&mut out);
        assert!(out.conversation.is_none());
        assert!(out.events.iter().any(|event| matches!(
            event,
            ChatEvent::Status {
                status: ChatStatus::Starting
            }
        )));
        let request: Value = serde_json::from_str(&out.writes[0]).unwrap();
        let mut failed = ProviderOutput::default();
        provider.handle_control_response(&json!({ "request_id": request["request_id"], "subtype": "error", "error": "unknown resume flag" }), &mut failed);
        assert!(failed.conversation.is_none());
        assert_eq!(
            failed.history_result,
            Some(Err("unknown resume flag".into()))
        );
        assert!(failed.events.iter().any(|event| matches!(
            event,
            ChatEvent::Status {
                status: ChatStatus::Failed { .. }
            }
        )));
    }

    #[test]
    fn successful_fork_initialization_releases_the_history_request() {
        let mut provider = ClaudeProvider::new("fork".into()).forking();
        let mut out = ProviderOutput::default();
        provider.start(&mut out);
        let request: Value = serde_json::from_str(&out.writes[0]).unwrap();
        let mut initialized = ProviderOutput::default();
        provider.handle_control_response(
            &json!({"request_id":request["request_id"], "subtype":"success", "response":{}}),
            &mut initialized,
        );
        assert_eq!(initialized.history_result, Some(Ok(())));
        assert!(initialized.events.iter().any(|event| matches!(
            event,
            ChatEvent::Status {
                status: ChatStatus::Idle
            }
        )));
    }

    #[test]
    fn background_subagents_outlive_the_turn_until_one_ends_without_them() {
        let (mut provider, mut snapshot) = started();
        let agent = json!({ "task_id": "a1", "task_type": "local_agent", "description": "Review" });
        let changed = |tasks: Value| json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": tasks });
        let result = json!({ "type": "result", "is_error": false });
        let ignored = json!([
            { "task_id": "b1", "task_type": "local_bash", "description": "Server" },
            { "task_id": "a2", "task_type": "local_agent", "ambient": true, "description": "Watch" },
        ]);
        let server = feed(&mut provider, &mut snapshot, changed(ignored));
        assert_eq!(server.background_agents, None);
        assert_eq!(server.background_work, Some(true));
        assert_eq!(
            feed(&mut provider, &mut snapshot, result.clone()).background_agents,
            Some(false)
        );
        let started = feed(&mut provider, &mut snapshot, changed(json!([agent])));
        assert_eq!(started.background_agents, Some(true));
        assert_eq!(started.background_work, None);
        assert_eq!(
            feed(&mut provider, &mut snapshot, result.clone()).background_agents,
            Some(true)
        );
        let finished = feed(&mut provider, &mut snapshot, changed(json!([])));
        assert_eq!(finished.background_agents, None);
        assert_eq!(
            feed(&mut provider, &mut snapshot, result).background_agents,
            Some(false)
        );
    }

    fn compacting_line(status: Value) -> Value {
        json!({ "type": "system", "subtype": "status", "status": status, "session_id": "s1" })
    }

    fn compact_boundary_line(trigger: &str) -> Value {
        json!({ "type": "system", "subtype": "compact_boundary", "uuid": "b1", "session_id": "s1",
            "compact_metadata": { "trigger": trigger, "pre_tokens": 180000 } })
    }

    fn kinds(snapshot: &ChatSnapshot) -> Vec<(ItemKind, &str)> {
        snapshot
            .items
            .iter()
            .map(|item| (item.kind, item.text.as_str()))
            .collect()
    }

    #[test]
    fn a_compaction_shows_while_it_runs_and_leaves_a_notice_instead_of_the_command() {
        let (mut provider, mut snapshot) = started();
        let mut out = ProviderOutput::default();
        provider
            .compact(Some(" keep the API notes "), &mut out)
            .unwrap();
        for event in &out.events {
            snapshot.apply(event);
        }
        assert_eq!(
            sent_user(&out).unwrap()["message"]["content"],
            "/compact keep the API notes"
        );
        assert!(snapshot.items.is_empty());
        feed(
            &mut provider,
            &mut snapshot,
            compacting_line(json!("compacting")),
        );
        assert!(snapshot.compacting);
        let done = feed(
            &mut provider,
            &mut snapshot,
            compact_boundary_line("manual"),
        );
        assert!(!snapshot.compacting);
        assert_eq!(snapshot.items[0].id, "b1");
        assert_eq!(kinds(&snapshot), [(ItemKind::Notice, "Context compacted")]);
        assert_eq!(written(&done)[0]["request"]["subtype"], "get_context_usage");
        let settled = feed(&mut provider, &mut snapshot, compacting_line(Value::Null));
        assert!(settled.events.is_empty());
    }

    #[test]
    fn an_automatic_compaction_mid_turn_leaves_the_turn_and_its_messages() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        feed(
            &mut provider,
            &mut snapshot,
            compacting_line(json!("compacting")),
        );
        assert!(snapshot.compacting);
        feed(&mut provider, &mut snapshot, compacting_line(Value::Null));
        assert!(!snapshot.compacting);
        feed(&mut provider, &mut snapshot, compact_boundary_line("auto"));
        assert_eq!(
            kinds(&snapshot),
            [
                (ItemKind::User, "go"),
                (ItemKind::Notice, "Context compacted")
            ]
        );
        assert_eq!(snapshot.status, ChatStatus::Busy);
    }

    #[test]
    fn a_compaction_asked_mid_turn_shows_queued_until_it_runs() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        sent(&mut provider, &mut snapshot, "/compact");
        assert_eq!(
            user_item(&snapshot, "/compact").status.as_deref(),
            Some(QUEUED)
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "subtype": "success", "is_error": false }),
        );
        assert_eq!(kinds(&snapshot), [(ItemKind::User, "go")]);
    }

    #[test]
    fn a_compaction_ended_without_a_boundary_stops_showing_with_its_turn() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "/compact");
        sent(&mut provider, &mut snapshot, "next");
        feed(
            &mut provider,
            &mut snapshot,
            compacting_line(json!("compacting")),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "subtype": "error_during_execution", "is_error": true }),
        );
        assert_eq!(snapshot.status, ChatStatus::Busy);
        assert!(!snapshot.compacting);
    }

    #[test]
    fn only_the_compact_command_counts_as_one() {
        assert!(is_compact_command("/compact"));
        assert!(is_compact_command("/compact keep the API notes"));
        assert!(!is_compact_command("/compaction-report"));
        assert!(!is_compact_command("compact"));
    }

    #[test]
    fn history_shows_a_compaction_as_a_notice_without_its_command_or_summary() {
        let lines = [
            json!({ "type": "user", "uuid": "u1", "message": { "content": "go" } }),
            json!({ "type": "system", "subtype": "compact_boundary", "uuid": "b1", "isMeta": false,
                "content": "Conversation compacted",
                "compactMetadata": { "trigger": "manual", "preTokens": 180000 } }),
            json!({ "type": "user", "uuid": "u2", "isCompactSummary": true, "isVisibleInTranscriptOnly": true,
                "message": { "content": "This session is being continued from a previous conversation." } }),
            json!({ "type": "user", "uuid": "u3", "isMeta": true,
                "message": { "content": "<local-command-caveat>Caveat</local-command-caveat>" } }),
            json!({ "type": "user", "uuid": "u4",
                "message": { "content": "<command-name>/compact</command-name>\n<command-message>compact</command-message>\n<command-args></command-args>" } }),
            json!({ "type": "user", "uuid": "u5",
                "message": { "content": "<local-command-stdout>Compacted </local-command-stdout>" } }),
            json!({ "type": "user", "uuid": "u6", "message": { "content": "next" } }),
        ];
        let text = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");

        let items = parse_history(&text);

        let shown: Vec<_> = items
            .iter()
            .map(|i| (i.id.as_str(), i.kind, i.text.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("u1", ItemKind::User, "go"),
                ("b1", ItemKind::Notice, "Context compacted"),
                ("u6", ItemKind::User, "next")
            ]
        );
    }

    fn api_retry_line(attempt: u64, error: &str) -> Value {
        json!({ "type": "system", "subtype": "api_retry", "attempt": attempt, "max_retries": 10,
            "retry_delay_ms": 5000, "error_status": 529, "error": error,
            "uuid": "u1", "session_id": "s1" })
    }

    #[test]
    fn an_api_retry_shows_until_the_next_response_without_adding_items() {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            api_retry_line(1, "overloaded"),
        );
        feed(
            &mut provider,
            &mut snapshot,
            api_retry_line(2, "rate_limit"),
        );
        assert!(snapshot.items.is_empty());
        assert_eq!(
            snapshot.retry,
            Some(ApiRetry {
                attempt: Some(2),
                max_retries: Some(10),
                reason: Some("rate limit".into()),
            })
        );
        let usage = json!({ "type": "rate_limit_event", "rate_limit_info": {} });
        feed(&mut provider, &mut snapshot, usage);
        assert!(snapshot.retry.is_some());
        let start = json!({ "type": "stream_event", "event": { "type": "message_start", "message": { "id": "m1" } } });
        let resumed = feed(&mut provider, &mut snapshot, start.clone());
        assert_eq!(snapshot.retry, None);
        assert!(resumed.events.contains(&ChatEvent::Retry { retry: None }));
        let again = feed(&mut provider, &mut snapshot, start);
        assert!(!again.events.contains(&ChatEvent::Retry { retry: None }));
    }

    #[test]
    fn an_api_retry_with_an_unknown_error_shows_no_reason_and_ends_with_the_turn() {
        let (mut provider, mut snapshot) = started();
        feed(&mut provider, &mut snapshot, api_retry_line(3, "unknown"));
        assert_eq!(snapshot.retry.as_ref().unwrap().reason, None);
        let result =
            json!({ "type": "result", "is_error": true, "result": "API Error: overloaded" });
        feed(&mut provider, &mut snapshot, result);
        assert_eq!(snapshot.retry, None);
    }

    #[test]
    fn a_structured_result_becomes_the_final_reply() {
        let (mut provider, mut snapshot) = started();
        let verdict = json!({ "verdict": "pass", "summary": "ok" });
        let result = json!({ "type": "result", "is_error": false, "structured_output": verdict });
        feed(&mut provider, &mut snapshot, result);
        let reply = snapshot.items.last().unwrap();
        assert_eq!(reply.kind, ItemKind::Assistant);
        assert_eq!(serde_json::from_str::<Value>(&reply.text).unwrap(), verdict);
        let plain = json!({ "type": "result", "is_error": false, "structured_output": null });
        let before = snapshot.items.len();
        feed(&mut provider, &mut snapshot, plain);
        assert_eq!(snapshot.items.len(), before);
    }

    #[test]
    fn a_wake_up_claude_scheduled_keeps_it_working_between_turns() {
        let (mut provider, mut snapshot) = started();
        let now = SystemTime::now();
        assert!(!provider.works_between_turns(now));
        let created = json!({ "id": "job", "recurring": true, "maxAgeMs": 60_000 });
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "user", "message": { "content": [] }, "tool_use_result": created }),
        );
        assert!(provider.works_between_turns(now));
    }

    #[test]
    fn background_commands_last_until_the_turn_that_reads_them_ends() {
        let (mut provider, mut snapshot) = started();
        let changed = |tasks: Value| json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": tasks });
        let result = json!({ "type": "result", "is_error": false });
        let command =
            json!([{ "task_id": "b1", "task_type": "local_bash", "description": "Checks" }]);
        assert_eq!(
            feed(&mut provider, &mut snapshot, changed(command)).background_work,
            Some(true)
        );
        snapshot.background_work = true;
        assert_eq!(
            feed(&mut provider, &mut snapshot, changed(json!([]))).background_work,
            None
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "system", "subtype": "init" }),
        );
        assert_eq!(snapshot.status, ChatStatus::Busy);
        let read = feed(&mut provider, &mut snapshot, result);
        assert_eq!(read.background_work, Some(false));
        assert_eq!(snapshot.status, ChatStatus::Idle);
    }

    fn init_with(fields: Value) -> Value {
        let mut init = json!({ "type": "system", "subtype": "init" });
        init.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        init
    }

    fn load_notices(snapshot: &ChatSnapshot) -> Vec<&str> {
        snapshot
            .items
            .iter()
            .filter(|item| item.id == LOAD_FAILURES_ID)
            .map(|item| item.text.as_str())
            .collect()
    }

    #[test]
    fn an_init_where_everything_loads_shows_no_notice() {
        let (mut provider, mut snapshot) = started();
        let init = init_with(json!({
            "mcp_servers": [
                { "name": "docs", "status": "connected", "source": "user" },
                { "name": "calendar", "status": "needs-auth", "source": "claudeai" },
                { "name": "search", "status": "pending", "source": "project" },
            ],
            "plugins": [{ "name": "formatter", "path": "/plugins/formatter" }],
        }));
        feed(&mut provider, &mut snapshot, init);
        assert!(load_notices(&snapshot).is_empty());
    }

    #[test]
    fn failed_mcp_servers_and_plugins_show_one_notice() {
        let (mut provider, mut snapshot) = started();
        let init = init_with(json!({
            "mcp_servers": [
                { "name": "docs", "status": "connected", "source": "user" },
                { "name": "local-db", "status": "failed", "source": "user" },
            ],
            "mcp_server_errors": [
                { "name": "tracker", "type": "url_missing_type", "message": "url requires a type" },
            ],
            "plugin_errors": [
                { "plugin": "linter", "type": "manifest", "message": "plugin.json is invalid" },
            ],
        }));
        feed(&mut provider, &mut snapshot, init);
        assert_eq!(
            load_notices(&snapshot),
            ["MCP server local-db failed to connect\n\
              MCP server tracker didn't load: url requires a type\n\
              Plugin linter didn't load: plugin.json is invalid"]
        );
        assert_eq!(snapshot.items.last().unwrap().kind, ItemKind::Notice);
    }

    #[test]
    fn each_turns_init_updates_the_notice_only_when_failures_change() {
        let (mut provider, mut snapshot) = started();
        let failed = |name: &str| {
            init_with(json!({ "mcp_servers": [{ "name": name, "status": "failed" }] }))
        };
        let reply = |id: &str| ChatEvent::Upsert {
            item: ChatItem::new(id, ItemKind::Assistant, "ok"),
        };
        let notice_index = |snapshot: &ChatSnapshot| {
            snapshot
                .items
                .iter()
                .position(|item| item.id == LOAD_FAILURES_ID)
        };

        feed(&mut provider, &mut snapshot, failed("local-db"));
        let first = notice_index(&snapshot);
        snapshot.apply(&reply("a1"));
        feed(&mut provider, &mut snapshot, failed("local-db"));
        assert_eq!(notice_index(&snapshot), first);

        snapshot.apply(&reply("a2"));
        feed(&mut provider, &mut snapshot, failed("search"));
        assert_eq!(
            load_notices(&snapshot),
            ["MCP server search failed to connect"]
        );
        assert_eq!(notice_index(&snapshot), Some(snapshot.items.len() - 1));

        feed(
            &mut provider,
            &mut snapshot,
            init_with(json!({ "mcp_servers": [] })),
        );
        assert!(load_notices(&snapshot).is_empty());
    }

    #[test]
    fn a_wake_turn_for_a_finished_subagent_runs_like_a_turn() {
        let (mut provider, mut snapshot) = started();
        let init = json!({ "type": "system", "subtype": "init" });
        let result = json!({ "type": "result", "is_error": false });
        feed(&mut provider, &mut snapshot, init.clone());
        assert_eq!(snapshot.status, ChatStatus::Idle);
        snapshot.background_agents = true;
        feed(&mut provider, &mut snapshot, init);
        assert_eq!(snapshot.status, ChatStatus::Busy);

        let mut out = ProviderOutput::default();
        provider.send("next", &[], &mut out).unwrap();
        assert!(out.writes.is_empty());
        let woke = feed(&mut provider, &mut snapshot, result.clone());
        assert_eq!(snapshot.status, ChatStatus::Busy);
        assert!(written(&woke).iter().any(|line| line["type"] == "user"));
        feed(&mut provider, &mut snapshot, result);
        assert_eq!(snapshot.status, ChatStatus::Idle);
    }

    fn feed(
        provider: &mut ClaudeProvider,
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

    fn written(out: &ProviderOutput) -> Vec<Value> {
        out.writes
            .iter()
            .map(|w| serde_json::from_str(w).unwrap())
            .collect()
    }

    fn started() -> (ClaudeProvider, ChatSnapshot) {
        let mut provider = ClaudeProvider::new("s1".into());
        let mut snapshot = ChatSnapshot::new(1);
        let mut out = ProviderOutput::default();
        provider.start(&mut out);
        assert_eq!(out.conversation.as_deref(), Some("s1"));
        for event in &out.events {
            snapshot.apply(event);
        }
        (provider, snapshot)
    }

    fn tool_request(id: &str, tool: &str, input: Value) -> Value {
        json!({ "type": "control_request", "request_id": id, "request": {
            "subtype": "can_use_tool", "tool_name": tool, "input": input,
        }})
    }

    fn resolve_unanswered(
        provider: &mut ClaudeProvider,
        snapshot: &ChatSnapshot,
        id: &str,
        default: PendingDefault,
    ) -> Value {
        let mut out = ProviderOutput::default();
        let response = provider.unattended_response(default);
        provider.respond(id, &response, snapshot, &mut out).unwrap();
        written(&out).remove(0)["response"]["response"].clone()
    }

    #[test]
    fn unanswered_requests_resolve_with_the_unattended_default() {
        let (mut provider, mut snapshot) = started();
        let pending = [
            tool_request("r1", "Bash", json!({ "command": "rm x" })),
            tool_request(
                "r2",
                ASK_USER_TOOL,
                json!({ "questions": [{ "question": "Which?", "options": [] }] }),
            ),
            tool_request("r3", EXIT_PLAN_TOOL, json!({ "plan": "1. Ship" })),
            tool_request("r4", "Edit", json!({ "file_path": "/a" })),
        ];
        for line in pending {
            feed(&mut provider, &mut snapshot, line);
        }
        assert_eq!(snapshot.pending.len(), 4);
        for id in ["r1", "r2", "r3"] {
            assert_eq!(
                resolve_unanswered(&mut provider, &snapshot, id, PendingDefault::Deny),
                json!({ "behavior": "deny", "message": UNANSWERED_MESSAGE }),
                "{id}"
            );
        }
        assert_eq!(
            resolve_unanswered(&mut provider, &snapshot, "r4", PendingDefault::Allow),
            json!({ "behavior": "allow", "updatedInput": { "file_path": "/a" } })
        );
    }

    #[test]
    fn launch_pins_the_session_and_grants_peer_repos() {
        let permission = ["--permission-mode".to_string(), "auto".to_string()];
        let fresh = launch_args("s1", false, &["/wt/b".into()], &permission);
        assert!(fresh.windows(2).any(|w| w == ["--session-id", "s1"]));
        assert!(fresh.windows(2).any(|w| w == ["--add-dir", "/wt/b"]));
        assert!(fresh.windows(2).any(|w| w == ["--permission-mode", "auto"]));
        assert!(fresh
            .windows(2)
            .any(|w| w == ["--permission-prompt-tool", "stdio"]));
        assert!(fresh
            .windows(2)
            .any(|w| w == ["--thinking-display", "summarized"]));
        let resumed = launch_args("s1", true, &[], &permission);
        assert!(resumed.windows(2).any(|w| w == ["--resume", "s1"]));
        assert!(!resumed.contains(&"--session-id".to_string()));
        assert!(resumed
            .windows(2)
            .any(|w| w == ["--permission-mode", "auto"]));
    }

    #[test]
    fn sends_images_as_base64_blocks_before_the_text() {
        let (mut provider, _) = started();
        let mut out = ProviderOutput::default();
        let image = ChatImage {
            media_type: "image/png".into(),
            data: "aGk=".into(),
        };
        provider.send("what is this?", &[image], &mut out).unwrap();
        assert_eq!(
            written(&out)[0]["message"]["content"],
            json!([
                { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "aGk=" } },
                { "type": "text", "text": "what is this?" },
            ])
        );
        let mut snapshot = ChatSnapshot::new(0);
        for event in &out.events {
            snapshot.apply(event);
        }
        let user = snapshot
            .items
            .iter()
            .find(|item| item.kind == ItemKind::User)
            .unwrap();
        assert_eq!(user.text, "what is this?");
        assert_eq!(user.images.len(), 1);
        assert_eq!(std::fs::read(&user.images[0]).unwrap(), b"hi");
    }

    #[test]
    fn a_message_whose_images_cannot_be_saved_counts_them() {
        let (mut provider, _) = started();
        let mut out = ProviderOutput::default();
        let image = ChatImage {
            media_type: "image/svg+xml".into(),
            data: "aGk=".into(),
        };
        provider.send("what is this?", &[image], &mut out).unwrap();
        let mut snapshot = ChatSnapshot::new(0);
        for event in &out.events {
            snapshot.apply(event);
        }
        let user = snapshot
            .items
            .iter()
            .find(|item| item.kind == ItemKind::User)
            .unwrap();
        assert_eq!(user.text, "what is this?\n[1 image]");
        assert!(user.images.is_empty());
    }

    #[test]
    fn transcript_messages_show_the_images_they_sent() {
        let image = |media_type: &str| json!({ "type": "image", "source": { "type": "base64", "media_type": media_type, "data": "aGk=" } });
        let entry = |uuid: &str, content: Value| {
            json!({ "type": "user", "uuid": uuid, "message": { "role": "user", "content": content } })
                .to_string()
        };
        let transcript = [
            entry(
                "u1",
                json!([image("image/png"), { "type": "text", "text": "what is this?" }]),
            ),
            entry("u2", json!([image("image/png")])),
            entry(
                "u3",
                json!([image("image/svg+xml"), { "type": "text", "text": "and this?" }]),
            ),
            entry("u4", json!([{ "type": "text", "text": "no images" }])),
        ]
        .join("\n");

        let items = parse_transcript(&transcript, None);
        let shown: Vec<_> = items
            .iter()
            .map(|item| (item.id.as_str(), item.text.as_str(), item.images.len()))
            .collect();
        assert_eq!(
            shown,
            [
                ("u1", "what is this?", 1),
                ("u2", "", 1),
                ("u3", "and this?\n[1 image]", 0),
                ("u4", "no images", 0),
            ]
        );
        assert_eq!(std::fs::read(&items[0].images[0]).unwrap(), b"hi");
    }

    #[test]
    fn repeated_reasoning_start_preserves_streamed_text() {
        let (mut provider, mut snapshot) = started();
        let start = json!({ "type": "stream_event", "event": { "type": "content_block_start", "index": 0, "content_block": { "type": "thinking" } } });
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "stream_event", "event": { "type": "message_start", "message": { "id": "m1" } } }),
        );
        feed(&mut provider, &mut snapshot, start.clone());
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 0, "delta": { "thinking": "Checking" } } }),
        );
        let out = feed(&mut provider, &mut snapshot, start);
        assert!(out.events.is_empty());
        let item = snapshot.item("m1:0").unwrap();
        assert_eq!(item.text, "Checking");
        assert_eq!(item.status.as_deref(), Some("inProgress"));
    }

    #[test]
    fn reasoning_lifecycle_ends_at_block_stop_before_the_final_message() {
        let (mut provider, mut snapshot) = started();
        for event in [
            json!({ "type": "message_start", "message": { "id": "m1" } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking" } }),
        ] {
            feed(
                &mut provider,
                &mut snapshot,
                json!({ "type": "stream_event", "event": event }),
            );
        }
        let item = snapshot.item("m1:0").unwrap();
        assert_eq!(item.status.as_deref(), Some("inProgress"));
        assert!(item.text.is_empty());
        for event in [
            json!({ "type": "content_block_delta", "index": 0, "delta": { "thinking": "Checking" } }),
            json!({ "type": "content_block_stop", "index": 0 }),
        ] {
            feed(
                &mut provider,
                &mut snapshot,
                json!({ "type": "stream_event", "event": event }),
            );
        }
        let item = snapshot.item("m1:0").unwrap();
        assert_eq!(item.status.as_deref(), Some("completed"));
        assert_eq!(item.text, "Checking");
    }

    #[test]
    fn streams_text_then_settles_on_the_final_message() {
        let (mut provider, mut snapshot) = started();
        let mut out = ProviderOutput::default();
        provider.send("hi", &[], &mut out).unwrap();
        assert_eq!(written(&out)[0]["message"]["content"], "hi");
        for event in &out.events {
            snapshot.apply(event);
        }
        let mut queued = ProviderOutput::default();
        provider.send("again", &[], &mut queued).unwrap();
        assert!(queued.writes.is_empty());
        assert!(!queued.starts_turn);
        for event in &queued.events {
            snapshot.apply(event);
        }

        let events = [
            json!({ "type": "stream_event", "event": { "type": "message_start", "message": { "id": "m1" } } }),
            json!({ "type": "stream_event", "event": { "type": "content_block_start", "index": 0, "content_block": { "type": "thinking" } } }),
            json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "hmm" } } }),
            json!({ "type": "assistant", "message": { "id": "m1", "content": [{ "type": "thinking", "thinking": "hmm." }] } }),
            json!({ "type": "stream_event", "event": { "type": "content_block_start", "index": 1, "content_block": { "type": "text" } } }),
            json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 1, "delta": { "type": "text_delta", "text": "Hel" } } }),
            json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 1, "delta": { "type": "text_delta", "text": "lo" } } }),
            json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 7, "delta": { "type": "text_delta", "text": "lost" } } }),
        ];
        for event in events {
            feed(&mut provider, &mut snapshot, event);
        }
        assert_eq!(snapshot.item("m1:1").unwrap().text, "Hello");
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "assistant", "message": { "id": "m1", "content": [{ "type": "text", "text": "Hello." }] } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "is_error": false }),
        );
        let texts: Vec<_> = snapshot.items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, ["hi", "again", "hmm.", "Hello."]);
        assert_eq!(snapshot.status, ChatStatus::Busy);
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "is_error": false }),
        );
        assert_eq!(snapshot.status, ChatStatus::Idle);
        assert!(out.writes[0].contains("get_context_usage"));
    }

    #[test]
    fn tool_approval_round_trip_marks_the_tool_result() {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "tu1", "name": "Bash", "input": { "command": "rm x" } },
            ] } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_request", "request_id": "r1", "request": {
                "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "rm x" },
                "permission_suggestions": [{ "type": "addRules" }],
            } }),
        );
        let PendingKind::Approval { decisions, .. } = &snapshot.pending[0].kind else {
            panic!("expected approval");
        };
        assert!(decisions.iter().any(|d| d.id == "allowAlways"));
        assert_eq!(snapshot.pending[0].detail.as_deref(), Some("$ rm x"));

        let mut out = ProviderOutput::default();
        let deny = ChatResponse {
            decision: Some("deny".into()),
            ..Default::default()
        };
        provider.respond("r1", &deny, &snapshot, &mut out).unwrap();
        let reply = &written(&out)[0];
        assert_eq!(reply["response"]["request_id"], "r1");
        assert_eq!(reply["response"]["response"]["behavior"], "deny");
        for event in &out.events {
            snapshot.apply(event);
        }
        assert!(snapshot.pending.is_empty());

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "user", "message": { "content": [
                { "type": "tool_result", "tool_use_id": "tu1", "content": "User rejected", "is_error": true },
            ] } }),
        );
        let item = snapshot.item("tu1").unwrap();
        assert_eq!(item.status.as_deref(), Some("failed"));
        assert!(item.detail.as_deref().unwrap().contains("User rejected"));
    }

    #[test]
    fn a_subagent_launch_command_links_the_chat_it_started() {
        let (mut provider, mut snapshot) = started();
        let command = "wtm task chat t2 --agent codex --message hi --subagent";
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "tu1", "name": "Bash", "input": { "command": command } },
            ] } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "user", "message": { "content": [
                { "type": "tool_result", "tool_use_id": "tu1", "content": r#"{"data":{"agent":"codex","continued":false,"conversationId":"th2","sessionId":"s2","subagent":true,"tab":"a1","taskId":"t2"},"ok":true}"# },
            ] } }),
        );
        let launch = snapshot
            .item("tu1")
            .unwrap()
            .subagent_launch
            .clone()
            .unwrap();
        assert_eq!(
            (launch.task_id.as_str(), launch.conversation_id.as_str()),
            ("t2", "th2")
        );
    }

    #[test]
    fn ask_user_question_answers_by_question_text() {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_request", "request_id": "q1", "request": {
                "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": { "questions": [
                    { "question": "Which DB?", "header": "DB", "multiSelect": false, "options": [{ "label": "Postgres", "description": "" }] },
                ] },
            } }),
        );
        let mut out = ProviderOutput::default();
        let response = ChatResponse {
            decision: None,
            answers: HashMap::from([("Which DB?".to_string(), vec!["Postgres".to_string()])]),
            ..Default::default()
        };
        provider
            .respond("q1", &response, &snapshot, &mut out)
            .unwrap();
        let reply = &written(&out)[0]["response"]["response"];
        assert_eq!(reply["behavior"], "allow");
        assert_eq!(reply["updatedInput"]["answers"]["Which DB?"], "Postgres");
    }

    #[test]
    fn ask_user_question_shows_the_questions_and_then_the_answers() {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "tu1", "name": "AskUserQuestion", "input": { "questions": [
                    { "question": "Which DB?", "header": "DB", "options": [] },
                    { "question": "Which cache?", "header": "Cache", "options": [] },
                ] } },
            ] } }),
        );
        let item = snapshot.item("tu1").unwrap();
        assert_eq!(item.kind, ItemKind::Question);
        assert_eq!(item.questions[0].header, "DB");
        assert_eq!(item.questions[0].answer, None);
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "user", "tool_use_result": { "answers": { "Which DB?": "Postgres" } },
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu1", "content": "answered" }] } }),
        );
        let item = snapshot.item("tu1").unwrap();
        assert_eq!(item.status.as_deref(), Some("completed"));
        assert_eq!(item.questions[0].answer.as_deref(), Some("Postgres"));
        assert_eq!(item.questions[1].answer, None);
    }

    #[test]
    fn history_restores_answered_questions() {
        let lines = [
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "tu1", "name": "AskUserQuestion", "input": { "questions": [
                    { "question": "Which DB?", "header": "DB", "options": [] },
                ] } },
            ] } }),
            json!({ "type": "user", "uuid": "u1", "toolUseResult": { "answers": { "Which DB?": "Postgres" } },
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu1", "content": "answered" }] } }),
        ];
        let text = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let items = parse_history(&text);
        assert_eq!(items[0].kind, ItemKind::Question);
        assert_eq!(items[0].questions[0].answer.as_deref(), Some("Postgres"));
    }

    #[test]
    fn history_stops_questions_left_without_an_answer() {
        let line = json!({ "type": "assistant", "message": { "id": "m1", "content": [
            { "type": "tool_use", "id": "tu1", "name": "AskUserQuestion", "input": { "questions": [
                { "question": "Which DB?", "header": "DB", "options": [] },
            ] } },
        ] } });
        let items = parse_session(&line.to_string(), &[]);
        assert_eq!(items[0].status.as_deref(), Some("stopped"));
    }

    #[test]
    fn a_rejected_question_keeps_the_reason() {
        let (mut provider, mut snapshot) = started();
        for message in [
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "tu1", "name": "AskUserQuestion", "input": { "questions": [
                    { "question": "Which DB?", "header": "DB", "options": [] },
                ] } },
            ] } }),
            json!({ "type": "user", "message": { "content": [
                { "type": "tool_result", "tool_use_id": "tu1", "content": "Not now", "is_error": true },
            ] } }),
        ] {
            feed(&mut provider, &mut snapshot, message);
        }
        let item = snapshot.item("tu1").unwrap();
        assert_eq!(item.status.as_deref(), Some("failed"));
        assert_eq!(item.text, "Not now");
    }

    #[test]
    fn unknown_control_requests_are_refused_and_cancellations_clear_pending() {
        let (mut provider, mut snapshot) = started();
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_request", "request_id": "x", "request": { "subtype": "hook_callback" } }),
        );
        assert_eq!(written(&out)[0]["response"]["subtype"], "error");
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_request", "request_id": "r2", "request": { "subtype": "can_use_tool", "tool_name": "Read", "input": { "file_path": "/a" } } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_cancel_request", "request_id": "r2" }),
        );
        assert!(snapshot.pending.is_empty());
    }

    #[test]
    fn error_results_surface_and_interrupt_only_while_busy() {
        let (mut provider, mut snapshot) = started();
        let mut out = ProviderOutput::default();
        provider.interrupt(&mut out);
        assert!(out.writes.is_empty());
        provider
            .send("go", &[], &mut ProviderOutput::default())
            .unwrap();
        provider.interrupt(&mut out);
        assert_eq!(written(&out)[0]["request"]["subtype"], "interrupt");
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "is_error": true, "errors": ["No conversation found"] }),
        );
        assert_eq!(snapshot.items.last().unwrap().kind, ItemKind::Error);
        assert!(provider
            .send("next", &[], &mut ProviderOutput::default())
            .is_ok());
    }

    fn turn_summary(snapshot: &ChatSnapshot) -> Option<&ChatItem> {
        snapshot
            .items
            .iter()
            .find(|item| item.kind == ItemKind::TurnSummary)
    }

    #[test]
    fn a_finished_turn_ends_with_its_duration_and_its_own_cost() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "type": "result", "subtype": "success", "is_error": false,
                "duration_ms": 1500, "total_cost_usd": 0.9,
                "model_usage_since_last_result": {
                    "opus": { "costUSD": 0.25 },
                    "haiku": { "costUSD": 0.05 },
                    "other": {},
                },
            }),
        );
        let summary = snapshot.items.last().unwrap();
        assert_eq!(summary.kind, ItemKind::TurnSummary);
        assert_eq!(summary.duration_ms, Some(1500));
        assert!((summary.cost_usd.unwrap() - 0.3).abs() < 1e-9);
    }

    #[test]
    fn a_turn_without_its_model_usage_shows_only_its_duration() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "is_error": false, "duration_ms": 900, "total_cost_usd": 0.9, "model_usage_since_last_result": {} }),
        );
        let summary = turn_summary(&snapshot).unwrap();
        assert_eq!(summary.duration_ms, Some(900));
        assert_eq!(summary.cost_usd, None);
    }

    #[test]
    fn a_result_without_duration_or_cost_adds_no_summary() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "is_error": false }),
        );
        assert!(turn_summary(&snapshot).is_none());
    }

    fn turn_result(duration_ms: u64, cost_usd: f64) -> Value {
        json!({
            "type": "result", "subtype": "success", "is_error": false,
            "duration_ms": duration_ms,
            "model_usage_since_last_result": { "opus": { "costUSD": cost_usd } },
        })
    }

    fn summaries(snapshot: &ChatSnapshot) -> Vec<(Option<u64>, Option<f64>)> {
        snapshot
            .items
            .iter()
            .filter(|item| item.kind == ItemKind::TurnSummary)
            .map(|item| (item.duration_ms, item.cost_usd))
            .collect()
    }

    #[test]
    fn a_turn_claude_starts_on_its_own_adds_to_the_summary_of_the_message() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        feed(&mut provider, &mut snapshot, turn_result(3000, 1.5));
        snapshot.background_work = true;
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "system", "subtype": "init" }),
        );
        assert_eq!(snapshot.status, ChatStatus::Busy);
        assert_eq!(summaries(&snapshot), []);

        feed(&mut provider, &mut snapshot, turn_result(2000, 0.5));
        assert_eq!(summaries(&snapshot), [(Some(5000), Some(2.0))]);
        assert_eq!(snapshot.items.last().unwrap().kind, ItemKind::TurnSummary);
    }

    #[test]
    fn a_result_nobody_asked_for_keeps_the_totals_it_does_not_report() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        feed(&mut provider, &mut snapshot, turn_result(3000, 1.5));
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "is_error": false }),
        );
        assert_eq!(summaries(&snapshot), [(Some(3000), Some(1.5))]);
    }

    #[test]
    fn each_message_keeps_its_own_summary() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        sent(&mut provider, &mut snapshot, "queued");
        feed(&mut provider, &mut snapshot, turn_result(60_000, 1.5));
        feed(&mut provider, &mut snapshot, turn_result(5000, 0.5));
        sent(&mut provider, &mut snapshot, "/compact");
        feed(&mut provider, &mut snapshot, turn_result(90_000, 0.25));
        assert_eq!(
            summaries(&snapshot),
            [
                (Some(60_000), Some(1.5)),
                (Some(5000), Some(0.5)),
                (Some(90_000), Some(0.25)),
            ]
        );
    }

    /// What Claude Code 2.1.319 prints after an interrupt cuts a turn waiting on a tool call.
    fn interrupted_turn() -> [Value; 3] {
        [
            json!({ "type": "assistant", "aborted": true, "parent_tool_use_id": null, "message": {
                "id": "m2", "role": "assistant", "content": [{ "type": "text", "text": "The" }], "stop_reason": null,
            } }),
            json!({ "type": "user", "parent_tool_use_id": null, "message": {
                "role": "user", "content": [{ "type": "text", "text": "[Request interrupted by user]" }],
            } }),
            json!({
                "type": "result", "subtype": "error_during_execution", "is_error": true, "num_turns": 3,
                "stop_reason": "tool_use", "terminal_reason": "aborted_streaming", "permission_denials": [],
                "errors": ["[ede_diagnostic] result_type=user last_content_type=n/a stop_reason=tool_use"],
            }),
        ]
    }

    fn feed_all(
        provider: &mut ClaudeProvider,
        snapshot: &mut ChatSnapshot,
        lines: impl IntoIterator<Item = Value>,
    ) -> ProviderOutput {
        let mut last = ProviderOutput::default();
        for line in lines {
            last = feed(provider, snapshot, line);
        }
        last
    }

    fn sent(provider: &mut ClaudeProvider, snapshot: &mut ChatSnapshot, text: &str) -> Vec<Value> {
        let mut out = ProviderOutput::default();
        provider.send(text, &[], &mut out).unwrap();
        for event in &out.events {
            snapshot.apply(event);
        }
        written(&out)
    }

    #[test]
    fn a_stopped_turn_is_marked_without_an_error_and_the_chat_continues() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        let mut stop = ProviderOutput::default();
        provider.interrupt(&mut stop);
        provider.interrupt(&mut stop);
        let requests = written(&stop);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["request"]["subtype"], "interrupt");
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_response", "response": {
                "subtype": "success", "request_id": requests[0]["request_id"], "response": { "still_queued": [] },
            } }),
        );

        let end = feed_all(&mut provider, &mut snapshot, interrupted_turn());
        assert!(end.completes_turn && end.interrupted);
        assert_eq!(snapshot.status, ChatStatus::Idle);
        assert!(!snapshot.has_error());
        assert!(!snapshot
            .items
            .iter()
            .any(|item| item.text.contains(DIAGNOSTIC_PREFIX)));
        let marker = snapshot.items.last().unwrap();
        assert_eq!(
            (marker.kind, marker.text.as_str()),
            (ItemKind::Notice, INTERRUPTED_NOTICE)
        );

        let next = sent(&mut provider, &mut snapshot, "next");
        assert_eq!(next[0]["message"]["content"], "next");
        assert_eq!(snapshot.status, ChatStatus::Busy);
    }

    fn user_item<'a>(snapshot: &'a ChatSnapshot, text: &str) -> &'a ChatItem {
        snapshot
            .items
            .iter()
            .rfind(|item| item.kind == ItemKind::User && item.text == text)
            .unwrap()
    }

    fn steer_queued(
        provider: &mut ClaudeProvider,
        snapshot: &mut ChatSnapshot,
        text: &str,
    ) -> Vec<Value> {
        let id = user_item(snapshot, text).id.clone();
        let mut out = ProviderOutput::default();
        provider.steer_queued(&id, &mut out).unwrap();
        for event in &out.events {
            snapshot.apply(event);
        }
        written(&out)
    }

    fn sent_user(out: &ProviderOutput) -> Option<Value> {
        written(out).into_iter().find(|line| line["type"] == "user")
    }

    fn interrupts(out: &ProviderOutput) -> bool {
        written(out)
            .iter()
            .any(|line| line["request"]["subtype"] == "interrupt")
    }

    #[test]
    fn messages_sent_mid_turn_wait_in_a_queue_until_the_turn_ends() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        assert!(sent(&mut provider, &mut snapshot, "use rebase").is_empty());
        assert_eq!(
            user_item(&snapshot, "use rebase").status.as_deref(),
            Some(QUEUED)
        );
        let next = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "subtype": "success", "is_error": false, "terminal_reason": "completed" }),
        );
        assert!(!next.interrupted);
        assert_eq!(
            sent_user(&next).unwrap()["message"]["content"],
            "use rebase"
        );
        assert_eq!(user_item(&snapshot, "use rebase").status, None);
    }

    fn completed_turn() -> Value {
        json!({ "type": "result", "subtype": "success", "is_error": false, "terminal_reason": "completed" })
    }

    fn release(
        provider: &mut ClaudeProvider,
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
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        sent(&mut provider, &mut snapshot, "use rebase");
        sent(&mut provider, &mut snapshot, "and squash");
        let held = user_item(&snapshot, "use rebase").id.clone();
        let mut out = ProviderOutput::default();
        assert_eq!(provider.hold_queued(&held, &mut out).unwrap(), "use rebase");

        let next = feed(&mut provider, &mut snapshot, completed_turn());
        assert_eq!(
            sent_user(&next).unwrap()["message"]["content"],
            "and squash"
        );
        let idle = feed(&mut provider, &mut snapshot, completed_turn());
        assert!(sent_user(&idle).is_none());
        assert_eq!(snapshot.status, ChatStatus::Idle);

        let edit = QueuedEdit {
            text: Some("use merge".into()),
            steer: false,
        };
        let released = release(&mut provider, &mut snapshot, &held, edit);
        assert_eq!(
            sent_user(&released).unwrap()["message"]["content"],
            "use merge"
        );
        assert_eq!(snapshot.item(&held).unwrap().text, "use merge");
        assert_eq!(snapshot.status, ChatStatus::Busy);
    }

    #[test]
    fn releasing_a_message_unchanged_mid_turn_keeps_it_queued() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        sent(&mut provider, &mut snapshot, "use rebase");
        let held = user_item(&snapshot, "use rebase").id.clone();
        let mut out = ProviderOutput::default();
        provider.hold_queued(&held, &mut out).unwrap();

        let released = release(&mut provider, &mut snapshot, &held, QueuedEdit::default());
        assert!(written(&released).is_empty());
        assert_eq!(
            snapshot.item(&held).unwrap().status.as_deref(),
            Some(QUEUED)
        );
        let next = feed(&mut provider, &mut snapshot, completed_turn());
        assert_eq!(
            sent_user(&next).unwrap()["message"]["content"],
            "use rebase"
        );
    }

    #[test]
    fn releasing_an_edited_message_to_steer_runs_its_new_text_next() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        sent(&mut provider, &mut snapshot, "use rebase");
        let held = user_item(&snapshot, "use rebase").id.clone();
        let mut out = ProviderOutput::default();
        provider.hold_queued(&held, &mut out).unwrap();

        let edit = QueuedEdit {
            text: Some("use merge".into()),
            steer: true,
        };
        let released = release(&mut provider, &mut snapshot, &held, edit);
        assert!(interrupts(&released));
        assert_eq!(
            snapshot.item(&held).unwrap().status.as_deref(),
            Some(STEERED)
        );
        let resumed = feed_all(&mut provider, &mut snapshot, interrupted_turn());
        assert_eq!(
            sent_user(&resumed).unwrap()["message"]["content"][1]["text"],
            "use merge"
        );
    }

    #[test]
    fn only_queued_messages_can_be_held_or_released() {
        let (mut provider, _) = started();
        let mut out = ProviderOutput::default();
        assert!(provider.hold_queued("missing", &mut out).is_err());
        assert!(provider
            .release_queued("missing", &QueuedEdit::default(), &mut out)
            .is_err());
    }

    #[test]
    fn steering_a_queued_message_interrupts_the_turn_and_runs_it_next_told_to_resume() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        sent(&mut provider, &mut snapshot, "use rebase");
        sent(&mut provider, &mut snapshot, "and squash");
        let steer = steer_queued(&mut provider, &mut snapshot, "and squash");
        assert_eq!(steer.len(), 1);
        assert_eq!(steer[0]["request"]["subtype"], "interrupt");
        let squash = user_item(&snapshot, "and squash").clone();
        assert_eq!(squash.status.as_deref(), Some(STEERED));
        let mut again = ProviderOutput::default();
        assert!(provider.steer_queued(&squash.id, &mut again).is_err());

        let resumed = feed_all(&mut provider, &mut snapshot, interrupted_turn());
        assert!(resumed.completes_turn && resumed.starts_turn && resumed.interrupted);
        let user = sent_user(&resumed).unwrap();
        assert_eq!(user["message"]["content"][0]["text"], STEER_CONTEXT);
        assert_eq!(user["message"]["content"][1]["text"], "and squash");
        assert!(!interrupts(&resumed));
        assert_eq!(snapshot.status, ChatStatus::Busy);
        assert_eq!(
            user_item(&snapshot, "and squash").status.as_deref(),
            Some(STEERED)
        );
        assert!(!snapshot.has_error());

        let last = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "subtype": "success", "is_error": false, "terminal_reason": "completed" }),
        );
        assert_eq!(
            sent_user(&last).unwrap()["message"]["content"],
            "use rebase"
        );
    }

    #[test]
    fn steers_run_in_order_each_cutting_the_turn_the_previous_one_started() {
        let (mut provider, mut snapshot) = started();
        let mut out = ProviderOutput::default();
        provider.steer("go", &mut out).unwrap();
        assert!(out.starts_turn);
        sent(&mut provider, &mut snapshot, "later");
        let mut first = ProviderOutput::default();
        provider.steer("use rebase", &mut first).unwrap();
        assert!(interrupts(&first));
        let mut second = ProviderOutput::default();
        provider.steer("and squash", &mut second).unwrap();
        assert!(second.writes.is_empty());

        let cut = feed_all(&mut provider, &mut snapshot, interrupted_turn());
        assert_eq!(
            sent_user(&cut).unwrap()["message"]["content"][1]["text"],
            "use rebase"
        );
        assert!(interrupts(&cut));
        let cut = feed_all(&mut provider, &mut snapshot, interrupted_turn());
        assert_eq!(
            sent_user(&cut).unwrap()["message"]["content"][1]["text"],
            "and squash"
        );
        assert!(!interrupts(&cut));
    }

    #[test]
    fn a_steer_that_lands_after_the_turn_finished_runs_as_a_plain_message() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        sent(&mut provider, &mut snapshot, "use rebase");
        steer_queued(&mut provider, &mut snapshot, "use rebase");
        let next = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "subtype": "success", "is_error": false, "terminal_reason": "completed" }),
        );
        assert!(!next.interrupted);
        assert_eq!(
            sent_user(&next).unwrap()["message"]["content"],
            "use rebase"
        );
    }

    #[test]
    fn a_steered_slash_command_runs_as_sent() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        sent(&mut provider, &mut snapshot, "/compact");
        assert_eq!(
            steer_queued(&mut provider, &mut snapshot, "/compact")[0]["request"]["subtype"],
            "interrupt"
        );
        let next = feed_all(&mut provider, &mut snapshot, interrupted_turn());
        assert_eq!(sent_user(&next).unwrap()["message"]["content"], "/compact");
    }

    #[test]
    fn queued_messages_can_be_removed_before_they_run() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        sent(&mut provider, &mut snapshot, "use rebase");
        let id = user_item(&snapshot, "use rebase").id.clone();
        let mut out = ProviderOutput::default();
        provider.unqueue(&id, &mut out).unwrap();
        assert_eq!(out.events, [ChatEvent::Remove { id: id.clone() }]);
        assert!(provider.unqueue(&id, &mut out).is_err());
        let end = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "result", "subtype": "success", "is_error": false }),
        );
        assert!(sent_user(&end).is_none());
        assert_eq!(snapshot.status, ChatStatus::Idle);
    }

    #[test]
    fn a_failed_interrupt_can_be_requested_again() {
        let (mut provider, mut snapshot) = started();
        sent(&mut provider, &mut snapshot, "go");
        let mut stop = ProviderOutput::default();
        provider.interrupt(&mut stop);
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_response", "response": {
                "subtype": "error", "request_id": written(&stop)[0]["request_id"], "error": "busy",
            } }),
        );
        let mut again = ProviderOutput::default();
        provider.interrupt(&mut again);
        assert_eq!(written(&again)[0]["request"]["subtype"], "interrupt");
    }

    #[test]
    fn claude_diagnostics_stay_out_of_reported_errors() {
        let (mut provider, mut snapshot) = started();
        let failed = |errors: Value| json!({ "type": "result", "subtype": "error_during_execution", "is_error": true, "errors": errors });
        feed(
            &mut provider,
            &mut snapshot,
            failed(json!([
                "[ede_diagnostic] result_type=assistant",
                "API overloaded"
            ])),
        );
        assert_eq!(snapshot.items.last().unwrap().text, "API overloaded");
        feed(
            &mut provider,
            &mut snapshot,
            failed(json!(["[ede_diagnostic] result_type=assistant"])),
        );
        assert_eq!(
            snapshot.items.last().unwrap().text,
            "Claude stopped with an error"
        );
    }

    fn unchecked_result(text: &str) -> Value {
        json!({
            "type": "result", "subtype": "success", "is_error": true, "result": text,
            "terminal_reason": "completed",
            "permission_denials": [{
                "tool_name": "Bash", "tool_use_id": "tu1", "tool_input": { "command": "ls" },
                "auto_mode_unchecked": "no_verdict",
            }],
        })
    }

    #[test]
    fn a_finished_turn_with_unchecked_actions_does_not_repeat_its_reply_as_an_error() {
        let (mut provider, mut snapshot) = started();
        let out = feed(&mut provider, &mut snapshot, unchecked_result("All done"));
        assert!(!snapshot.has_error());
        assert!(snapshot.items.iter().all(|item| item.text != "All done"));
        assert!(out.completes_turn);
        assert_eq!(out.denials.len(), 1);
    }

    #[test]
    fn a_failed_turn_with_unchecked_actions_still_shows_its_error() {
        for (field, value) in [
            ("api_error_status", json!(529)),
            ("api_error", json!("usage_limit_reached")),
            ("subtype", json!("error_during_execution")),
            ("terminal_reason", json!("api_error")),
        ] {
            let (mut provider, mut snapshot) = started();
            let mut failed = unchecked_result("API Error: overloaded");
            failed[field] = value;
            feed(&mut provider, &mut snapshot, failed);
            assert!(snapshot.has_error(), "{field}");
        }
    }

    #[test]
    fn a_turn_the_usage_limit_refused_ends_with_when_it_renews() {
        let (mut provider, mut snapshot) = started();
        let limited = |status: &str| json!({ "type": "rate_limit_event", "rate_limit_info": { "status": status, "resetsAt": 1_790_809_800 } });
        let failed =
            json!({ "type": "result", "is_error": true, "result": "You've hit your limit" });
        let resets_at = |snapshot: &ChatSnapshot| snapshot.items.last().unwrap().limit_resets_at;

        feed(&mut provider, &mut snapshot, limited("rejected"));
        feed(&mut provider, &mut snapshot, failed.clone());
        assert_eq!(resets_at(&snapshot), Some(1_790_809_800));

        feed(&mut provider, &mut snapshot, failed.clone());
        assert_eq!(resets_at(&snapshot), None);

        feed(&mut provider, &mut snapshot, limited("rejected"));
        feed(&mut provider, &mut snapshot, limited("allowed"));
        feed(&mut provider, &mut snapshot, failed);
        assert_eq!(resets_at(&snapshot), None);

        let reported = json!({
            "type": "result", "is_error": true, "result": "You've hit your limit",
            "api_error": "usage_limit_reached",
            "api_error_params": { "rate_limit_info": { "status": "rejected", "resetsAt": 1_790_900_000 } },
        });
        feed(&mut provider, &mut snapshot, reported);
        assert_eq!(resets_at(&snapshot), Some(1_790_900_000));
    }

    #[test]
    fn a_turn_tells_whether_the_service_refused_it() {
        let blocked = |error: Value, is_error: bool| {
            let (mut provider, mut snapshot) = started();
            let said = json!({ "type": "assistant", "error": error, "message": { "id": "m1", "content": [] } });
            feed(&mut provider, &mut snapshot, said);
            let ended = json!({ "type": "result", "is_error": is_error, "result": "Stopped" });
            feed(&mut provider, &mut snapshot, ended).blocked
        };
        let signed_out = Some(BlockKind::SignedOut);
        assert_eq!(blocked(json!("authentication_failed"), true), signed_out);
        assert_eq!(
            blocked(json!("billing_error"), true),
            Some(BlockKind::UsageLimit)
        );
        assert_eq!(blocked(json!("rate_limit"), false), None);
        assert_eq!(blocked(json!("server_error"), true), None);
        assert_eq!(blocked(Value::Null, true), None);
    }

    #[test]
    fn results_report_the_tool_calls_dont_ask_denied() {
        let (mut provider, mut snapshot) = started();
        let result = json!({
            "type": "result",
            "is_error": false,
            "permission_denials": [
                { "tool_name": "Bash", "tool_use_id": "tu1", "tool_input": { "command": "gh pr list" } },
                { "tool_name": "Bash" },
            ],
        });
        let out = feed(&mut provider, &mut snapshot, result);
        assert_eq!(
            out.denials,
            [PermissionDenial {
                tool_use_id: "tu1".into(),
                tool: "Bash".into(),
                input: json!({ "command": "gh pr list" }),
            }]
        );
    }

    #[test]
    fn history_shows_a_skill_command_as_the_prompt_the_user_typed() {
        let lines = [
            json!({ "type": "user", "uuid": "u1", "message": { "content": "<command-message>review-pr</command-message>\n<command-name>/review-pr</command-name>\n<command-args>42 carefully</command-args>" } }),
            json!({ "type": "user", "uuid": "u2", "isMeta": true, "message": { "content": [{ "type": "text", "text": "Skill body" }] } }),
            json!({ "type": "user", "uuid": "u3", "message": { "content": "<command-message>bump</command-message>\n<command-name>/bump</command-name>" } }),
            json!({ "type": "user", "uuid": "u4", "message": { "content": "<command-message>tidy</command-message>\n<command-name>/tidy</command-name>\n<command-args></command-args>" } }),
        ];
        let text = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");

        let items = parse_history(&text);

        let prompts: Vec<_> = items.iter().map(|i| (i.kind, i.text.as_str())).collect();
        assert_eq!(
            prompts,
            [
                (ItemKind::User, "/review-pr 42 carefully"),
                (ItemKind::User, "/bump"),
                (ItemKind::User, "/tidy")
            ]
        );
    }

    #[test]
    fn history_keeps_the_visible_conversation_only() {
        let lines = [
            json!({ "type": "ai-title", "aiTitle": "x" }),
            json!({ "type": "user", "uuid": "u1", "message": { "role": "user", "content": "Create hello.txt" } }),
            json!({ "type": "user", "uuid": "u0", "isMeta": true, "message": { "content": "meta" } }),
            json!({ "type": "user", "uuid": "u2", "message": { "content": "<command-name>/clear</command-name>" } }),
            json!({ "type": "assistant", "message": { "id": "m1", "content": [{ "type": "thinking", "thinking": "plan" }] } }),
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "tu1", "name": "Write", "input": { "file_path": "/f/hello.txt", "content": "hi" } },
            ] } }),
            json!({ "type": "user", "uuid": "u3", "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu1", "content": "ok" }] } }),
            json!({ "type": "assistant", "isSidechain": true, "message": { "id": "side", "content": [{ "type": "text", "text": "hidden" }] } }),
            json!({ "type": "assistant", "message": { "id": "m2", "content": [{ "type": "text", "text": "Done" }] } }),
        ];
        let text = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n{broken";
        let items = parse_history(&text);
        let kinds: Vec<_> = items.iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            [
                ItemKind::User,
                ItemKind::Reasoning,
                ItemKind::FileChange,
                ItemKind::Assistant
            ]
        );
        assert_eq!(items[2].status.as_deref(), Some("completed"));
    }

    #[test]
    fn read_paths_are_sent_without_details_live_and_after_reopening() {
        use crate::chat::detail::{for_pane, DetailLimits};

        let message = json!({ "type": "assistant", "message": { "id": "m1", "content": [
            { "type": "tool_use", "id": "r1", "name": "Read", "input": { "file_path": "/a.txt" } },
            { "type": "tool_use", "id": "r2", "name": "Read", "input": { "file_path": "/a.txt", "offset": 10 } },
            { "type": "tool_use", "id": "r3", "name": "NotebookRead", "input": { "notebook_path": "/b.ipynb" } },
            { "type": "tool_use", "id": "r4", "name": "Read", "input": { "file_path": "" } },
        ] } });
        let (mut provider, mut snapshot) = started();
        feed(&mut provider, &mut snapshot, message.clone());
        let history = parse_history(&message.to_string());

        for items in [&snapshot.items, &history] {
            let shown: Vec<_> = items
                .iter()
                .map(|item| {
                    let shown = for_pane(item, None, DetailLimits::default());
                    let payload = serde_json::to_value(shown).unwrap();
                    assert!(payload.get("detail").is_none());
                    payload.get("readPath").cloned()
                })
                .collect();
            assert_eq!(
                shown,
                [
                    Some(json!("/a.txt")),
                    Some(json!("/a.txt")),
                    Some(json!("/b.ipynb")),
                    None
                ]
            );
        }
    }

    #[test]
    fn history_marks_interrupted_turns_and_the_messages_that_steered_them() {
        let lines = [
            json!({ "type": "user", "uuid": "u1", "message": { "content": "Rebase the branch" } }),
            json!({ "type": "user", "uuid": "u2", "message": { "content": [{ "type": "text", "text": "[Request interrupted by user]" }] } }),
            json!({ "type": "user", "uuid": "u3", "message": { "content": [
                { "type": "text", "text": STEER_CONTEXT },
                { "type": "text", "text": "Use merge instead" },
            ] } }),
            json!({ "type": "user", "uuid": "u4", "message": { "content": "[Request interrupted by user for tool use]" } }),
        ];
        let text = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let items = parse_history(&text);
        let shown: Vec<_> = items
            .iter()
            .map(|item| (item.kind, item.text.as_str(), item.status.as_deref()))
            .collect();
        assert_eq!(
            shown,
            [
                (ItemKind::User, "Rebase the branch", None),
                (ItemKind::Notice, INTERRUPTED_NOTICE, None),
                (ItemKind::User, "Use merge instead", Some(STEERED)),
                (ItemKind::Notice, INTERRUPTED_NOTICE, None),
            ]
        );
    }

    fn agent_call(id: &str, description: &str) -> Value {
        json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "id": format!("m-{id}"), "content": [
            { "type": "tool_use", "id": id, "name": "Agent", "input": { "description": description, "prompt": "Look around", "subagent_type": "Explore" } },
        ] } })
    }

    fn step(parent: &str, message: &str, block: Value) -> Value {
        json!({ "type": "assistant", "parent_tool_use_id": parent, "message": { "id": message, "content": [block] } })
    }

    fn result_of(call: &str, content: &str, launch: Value) -> Value {
        json!({ "type": "user", "tool_use_result": launch, "message": { "content": [
            { "type": "tool_result", "tool_use_id": call, "content": content },
        ] } })
    }

    #[test]
    fn subagent_steps_nest_under_their_agent_call() {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            agent_call("a1", "Find the bug"),
        );
        feed(
            &mut provider,
            &mut snapshot,
            agent_call("a2", "Read the docs"),
        );
        feed(
            &mut provider,
            &mut snapshot,
            step(
                "a1",
                "s1",
                json!({ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } }),
            ),
        );
        feed(
            &mut provider,
            &mut snapshot,
            step("a2", "s2", json!({ "type": "text", "text": "Reading" })),
        );
        feed(
            &mut provider,
            &mut snapshot,
            step(
                "a2",
                "s3",
                json!({ "type": "tool_use", "id": "t2", "name": TODO_TOOL, "input": { "todos": [{ "content": "sub", "status": "pending" }] } }),
            ),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "user", "parent_tool_use_id": "a1", "message": { "content": [
            { "type": "tool_result", "tool_use_id": "t1", "content": "src" },
        ] } }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            result_of(
                "a1",
                "Found it",
                json!({ "status": "completed", "agentId": "x1" }),
            ),
        );

        let agent = snapshot.item("a1").unwrap();
        assert_eq!(agent.kind, ItemKind::Agent);
        assert_eq!(agent.title.as_deref(), Some("Find the bug"));
        assert_eq!(agent.detail.as_deref(), Some("Look around"));
        assert_eq!(agent.text, "Found it");
        assert_eq!(agent.status.as_deref(), Some("completed"));
        assert!(agent.parent.is_none());
        let command = snapshot.item("t1").unwrap();
        assert_eq!(command.parent.as_deref(), Some("a1"));
        assert_eq!(command.status.as_deref(), Some("completed"));
        assert_eq!(snapshot.item("s2:0").unwrap().parent.as_deref(), Some("a2"));
        assert_eq!(
            snapshot.item("a2").unwrap().status.as_deref(),
            Some("inProgress")
        );
        assert!(snapshot.controls.todos.is_empty());

        feed(
            &mut provider,
            &mut snapshot,
            step(
                "forked-command-review",
                "s4",
                json!({ "type": "text", "text": "Skill step" }),
            ),
        );
        assert!(snapshot.item("s4:0").unwrap().parent.is_none());
    }

    #[test]
    fn background_subagents_finish_on_their_task_notification() {
        let (mut provider, mut snapshot) = started();
        feed(&mut provider, &mut snapshot, agent_call("a1", "Review"));
        feed(
            &mut provider,
            &mut snapshot,
            result_of(
                "a1",
                "Async agent launched",
                json!({ "isAsync": true, "status": "async_launched", "agentId": "x1" }),
            ),
        );
        assert_eq!(
            snapshot.item("a1").unwrap().status.as_deref(),
            Some("inProgress")
        );
        assert!(snapshot.item("a1").unwrap().text.is_empty());

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "system", "subtype": "task_notification", "task_id": "x1", "status": "completed", "summary": "All good" }),
        );
        let agent = snapshot.item("a1").unwrap();
        assert_eq!(agent.status.as_deref(), Some("completed"));
        assert_eq!(agent.text, "All good");

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "system", "subtype": "task_notification", "tool_use_id": "a1", "status": "stopped", "summary": "" }),
        );
        let agent = snapshot.item("a1").unwrap();
        assert_eq!(agent.status.as_deref(), Some("stopped"));
        assert_eq!(agent.text, "All good");
    }

    #[test]
    fn history_rebuilds_subagent_runs_from_their_transcripts() {
        let main = [
            json!({ "type": "user", "uuid": "u1", "message": { "content": "Investigate" } }),
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "a1", "name": "Agent", "input": { "description": "Look", "prompt": "Look around" } },
                { "type": "tool_use", "id": "a2", "name": "Task", "input": { "description": "Wait", "prompt": "Wait" } },
                { "type": "tool_use", "id": "a3", "name": "Agent", "input": { "description": "Queue", "prompt": "Queue" } },
            ] } }),
            json!({ "type": "user", "toolUseResult": { "isAsync": true, "status": "async_launched", "agentId": "x3" }, "message": { "content": [
                { "type": "tool_result", "tool_use_id": "a3", "content": "Async agent launched" },
            ] } }),
            json!({ "type": "attachment", "attachment": { "type": "queued_command", "prompt": "<task-notification>\n<task-id>x3</task-id>\n<status>failed</status>\n<summary>Queue broke</summary>\n</task-notification>" } }),
            json!({ "type": "user", "isMeta": true, "origin": { "handback": true, "senderTaskId": "x1", "handbackReportText": "Full report" }, "message": { "content": "Another Claude session sent a message" } }),
            json!({ "type": "user", "toolUseResult": { "status": "completed", "agentId": "x1" }, "message": { "content": [
                { "type": "tool_result", "tool_use_id": "a1", "content": [{ "type": "text", "text": "Looked" }] },
            ] } }),
            json!({ "type": "user", "toolUseResult": { "isAsync": true, "status": "async_launched", "agentId": "x2" }, "message": { "content": [
                { "type": "tool_result", "tool_use_id": "a2", "content": "Async agent launched" },
            ] } }),
            json!({ "type": "user", "message": { "content": "<task-notification>\n<task-id>x2</task-id>\n<status>completed</status>\n<summary>Agent done</summary>\n<result>Waited well</result>\n</task-notification>" } }),
            json!({ "type": "user", "isMeta": true, "origin": { "handback": true, "senderTaskId": "x2", "handbackReportText": "Waited report" }, "message": { "content": "Another Claude session sent a message" } }),
        ];
        let sidechain = [
            json!({ "type": "user", "isSidechain": true, "message": { "content": "Look around" } }),
            json!({ "type": "assistant", "isSidechain": true, "message": { "id": "s1", "content": [{ "type": "text", "text": "Checking" }] } }),
            json!({ "type": "assistant", "isSidechain": true, "message": { "id": "s1", "content": [
                { "type": "tool_use", "id": "t1", "name": "Read", "input": { "file_path": "/a" } },
            ] } }),
            json!({ "type": "user", "isSidechain": true, "message": { "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "x" }] } }),
        ];
        let lines = |lines: &[Value]| {
            lines
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let items = parse_session(&lines(&main), &[("a1".into(), lines(&sidechain))]);

        let summary: Vec<_> = items
            .iter()
            .map(|item| (item.id.as_str(), item.kind, item.parent.as_deref()))
            .collect();
        assert_eq!(
            summary,
            [
                ("u1", ItemKind::User, None),
                ("a1", ItemKind::Agent, None),
                ("a2", ItemKind::Agent, None),
                ("a3", ItemKind::Agent, None),
                ("s1:0", ItemKind::Assistant, Some("a1")),
                ("t1", ItemKind::Tool, Some("a1")),
            ]
        );
        assert_eq!(items[1].text, "Full report");
        assert_eq!(items[2].text, "Waited report");
        assert_eq!(items[2].status.as_deref(), Some("completed"));
        assert_eq!(items[3].text, "Queue broke");
        assert_eq!(items[3].status.as_deref(), Some("failed"));
        assert_eq!(items[5].status.as_deref(), Some("completed"));
        assert_eq!(parse_history(&lines(&main)).len(), 4);
    }

    #[test]
    fn reloaded_runs_without_a_report_stop_and_forked_skill_steps_stay_in_the_main_chat() {
        let main = [
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "a1", "name": "Agent", "input": { "description": "Never reported" } },
                { "type": "tool_use", "id": "sk1", "name": "Skill", "input": { "skill": "review" } },
            ] } }),
            json!({ "type": "user", "toolUseResult": { "isAsync": true, "status": "async_launched", "agentId": "x1" }, "message": { "content": [
                { "type": "tool_result", "tool_use_id": "a1", "content": "Async agent launched" },
            ] } }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let skill = json!({ "type": "assistant", "isSidechain": true, "message": { "id": "k1", "content": [{ "type": "text", "text": "Reviewing" }] } }).to_string();
        let items = parse_session(&main, &[("sk1".into(), skill)]);
        assert_eq!(items[0].status.as_deref(), Some("stopped"));
        let step = items.iter().find(|item| item.id == "k1:0").unwrap();
        assert!(step.parent.is_none());
    }

    #[test]
    fn subagent_transcripts_are_found_by_their_meta_tool_call() {
        let dir = std::env::temp_dir().join(format!("wm-claude-subagents-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let subagents = dir.join("s1/subagents");
        fs::create_dir_all(&subagents).unwrap();
        fs::write(
            subagents.join("agent-x1.meta.json"),
            json!({ "toolUseId": "a1" }).to_string(),
        )
        .unwrap();
        fs::write(subagents.join("agent-x1.jsonl"), "side").unwrap();
        fs::write(
            subagents.join("agent-x2.meta.json"),
            json!({ "parentAgentId": "x1" }).to_string(),
        )
        .unwrap();
        fs::write(subagents.join("agent-x2.jsonl"), "nested").unwrap();
        assert_eq!(
            subagent_transcripts(&dir.join("s1.jsonl")),
            [("a1".to_string(), "side".to_string())]
        );
        assert!(subagent_transcripts(&dir.join("missing.jsonl")).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_dir_falls_back_to_the_transcript_cwd() {
        let home = std::env::temp_dir().join(format!("wm-claude-dirs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let long = format!("/tmp/{}", "a".repeat(210));
        for (name, cwd) in [
            ("-shortened-1a2b", long.as_str()),
            ("-tmp-accion-x", "/tmp/acción"),
        ] {
            let dir = home.join(".claude/projects").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("s.jsonl"),
                format!(
                    "{{\"type\":\"queue-operation\"}}\n{}\n",
                    json!({ "cwd": cwd })
                ),
            )
            .unwrap();
        }
        assert_eq!(
            resolve_project_dir(&home, &long),
            Some(home.join(".claude/projects/-shortened-1a2b"))
        );
        assert_eq!(
            resolve_project_dir(&home, "/tmp/acción"),
            Some(home.join(".claude/projects/-tmp-accion-x"))
        );
        assert_eq!(resolve_project_dir(&home, "/tmp/other"), None);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn session_file_uses_the_claude_project_encoding() {
        let home = std::env::temp_dir().join(format!("wm-claude-home-{}", std::process::id()));
        let dir = home.join(".claude/projects/-tmp-my-repo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("s1.jsonl"), "").unwrap();
        assert_eq!(
            session_file(&home, "/tmp/my.repo", "s1"),
            Some(dir.join("s1.jsonl"))
        );
        assert!(session_file(&home, "/elsewhere", "s1").is_some());
        assert!(session_file(&home, "/tmp/my.repo", "s2").is_none());
        let _ = fs::remove_dir_all(home);
    }

    fn initialized() -> (ClaudeProvider, ChatSnapshot) {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_response", "response": { "subtype": "success", "request_id": "wm-1", "response": {
                "current_permission_mode": "default",
                "models": [
                    { "value": "default", "resolvedModel": "claude-opus-5-5[1m]", "displayName": "Default", "supportedEffortLevels": ["low", "high"], "supportsAutoMode": true },
                    { "value": "opus[1m]", "resolvedModel": "claude-opus-5-5[1m]", "displayName": "Opus", "supportedEffortLevels": ["low", "high"] },
                    { "value": "haiku", "resolvedModel": "claude-haiku-4-5", "displayName": "Haiku", "supportedEffortLevels": [] },
                ],
                "commands": [
                    { "name": "model", "description": "Set the AI model", "argumentHint": "[model]" },
                    { "name": "compact", "description": "Free up context", "argumentHint": "" },
                    { "name": "color", "description": "Prompt bar color", "argumentHint": "" },
                    { "name": "review", "description": "Review changes", "argumentHint": "[pr]" },
                ],
            } } }),
        );
        (provider, snapshot)
    }

    #[test]
    fn initialize_fills_models_modes_and_ui_commands() {
        let (mut provider, mut snapshot) = initialized();
        let controls = &snapshot.controls;
        assert_eq!(controls.models.len(), 3);
        assert_eq!(controls.mode.as_deref(), Some("default"));
        assert!(controls.modes.iter().any(|m| m.id == "auto"));
        let action = |name: &str| {
            controls
                .commands
                .iter()
                .find(|c| c.name == name)
                .map(|c| c.action.clone())
        };
        assert_eq!(action("model"), Some(CommandAction::Model));
        assert_eq!(action("compact"), Some(CommandAction::Compact));
        assert_eq!(
            action("plan"),
            Some(CommandAction::Mode {
                mode: "plan".into()
            })
        );
        assert_eq!(
            action("review"),
            Some(CommandAction::Insert {
                text: "/review ".into()
            })
        );

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "system", "subtype": "init", "permissionMode": "acceptEdits", "terminal_slash_commands": ["color"] }),
        );
        assert!(snapshot.controls.commands.iter().all(|c| c.name != "color"));
        assert_eq!(snapshot.controls.mode.as_deref(), Some("acceptEdits"));

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_response", "response": { "subtype": "success", "request_id": "wm-2", "response": {
                "effective": {}, "applied": { "model": "claude-opus-5-5[1m]", "effort": "high" },
            } } }),
        );
        assert_eq!(snapshot.controls.model.as_deref(), Some("opus[1m]"));
        assert_eq!(snapshot.controls.effort.as_deref(), Some("high"));

        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_response", "response": { "subtype": "success", "request_id": "wm-3", "response": {
                "totalTokens": 87134, "maxTokens": 200000,
            } } }),
        );
        assert_eq!(
            snapshot.controls.context,
            Some(ContextUsage {
                used: 87134,
                max: 200000
            })
        );
    }

    #[test]
    fn context_usage_measures_against_the_model_window_not_the_compaction_window() {
        let (mut provider, mut snapshot) = initialized();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_response", "response": { "subtype": "success", "request_id": "wm-3", "response": {
                "totalTokens": 87134, "maxTokens": 200000, "rawMaxTokens": 1000000,
            } } }),
        );
        assert_eq!(
            snapshot.controls.context,
            Some(ContextUsage {
                used: 87134,
                max: 1000000
            })
        );
    }

    #[test]
    fn configure_sends_the_matching_control_requests() {
        let (mut provider, _) = initialized();
        let mut out = ProviderOutput::default();
        provider
            .configure(&ChatSetting::Model("haiku".into()), &mut out)
            .unwrap();
        provider
            .configure(&ChatSetting::Effort("low".into()), &mut out)
            .unwrap();
        provider
            .configure(&ChatSetting::Mode("plan".into()), &mut out)
            .unwrap();
        provider
            .configure(&ChatSetting::Mode("bypassPermissions".into()), &mut out)
            .unwrap();
        assert!(provider
            .configure(&ChatSetting::Mode("unknown".into()), &mut out)
            .is_err());
        let requests: Vec<_> = written(&out)
            .into_iter()
            .map(|w| w["request"].clone())
            .collect();
        assert_eq!(
            requests[0],
            json!({ "subtype": "set_model", "model": "haiku" })
        );
        assert_eq!(
            requests[1],
            json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "low" } })
        );
        assert_eq!(
            requests[2],
            json!({ "subtype": "set_permission_mode", "mode": "plan" })
        );
        assert_eq!(
            requests[3],
            json!({ "subtype": "set_permission_mode", "mode": "bypassPermissions" })
        );
        let mut out = ProviderOutput::default();
        provider.compact(None, &mut out).unwrap();
        assert_eq!(written(&out)[0]["message"]["content"], "/compact");
        let mut out = ProviderOutput::default();
        assert!(provider.configure(&ChatSetting::Hooks, &mut out).is_err());
        assert!(out.writes.is_empty());
    }

    #[test]
    fn a_model_or_effort_shows_once_claude_takes_it_and_tells_when_it_does_not() {
        for (setting, fallback) in [
            (
                ChatSetting::Model("haiku".into()),
                "Could not change the model",
            ),
            (
                ChatSetting::Effort("low".into()),
                "Could not change the effort",
            ),
        ] {
            let (mut provider, mut snapshot) = initialized();
            let shown = |snapshot: &ChatSnapshot| {
                let controls = snapshot.controls.clone();
                (controls.model, controls.effort)
            };
            let before = shown(&snapshot);
            for (subtype, taken) in [("error", false), ("success", true)] {
                let mut out = ProviderOutput::default();
                provider.configure(&setting, &mut out).unwrap();
                assert!(provider.configuring());
                assert_eq!(shown(&snapshot), before);
                let id = written(&out)[0]["request_id"].clone();
                feed(
                    &mut provider,
                    &mut snapshot,
                    json!({ "type": "control_response", "response": { "subtype": subtype, "request_id": id } }),
                );
                assert!(!provider.configuring());
                assert_eq!(shown(&snapshot) != before, taken);
                assert_eq!(snapshot.items.last().unwrap().text, fallback);
            }
        }
    }

    #[test]
    fn permission_mode_changes_only_after_success_and_reports_rejections() {
        let (mut provider, mut snapshot) = initialized();
        let mut out = ProviderOutput::default();
        provider
            .configure(&ChatSetting::Mode("bypassPermissions".into()), &mut out)
            .unwrap();
        assert_eq!(provider.controls.mode.as_deref(), Some("default"));
        let id = written(&out)[0]["request_id"].clone();
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "type": "control_response", "response": {
                    "subtype": "error", "request_id": id, "error": "Disabled by organization"
                }
            }),
        );
        assert_eq!(snapshot.controls.mode.as_deref(), Some("default"));
        assert_eq!(
            snapshot.items.last().unwrap().text,
            "Disabled by organization"
        );

        let mut out = ProviderOutput::default();
        provider
            .configure(&ChatSetting::Mode("auto".into()), &mut out)
            .unwrap();
        let id = written(&out)[0]["request_id"].clone();
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "type": "control_response", "response": {
                    "subtype": "success", "request_id": id, "response": {}
                }
            }),
        );
        assert_eq!(snapshot.controls.mode.as_deref(), Some("auto"));
    }

    #[test]
    fn unavailable_auto_mode_keeps_the_cli_reported_mode() {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "type": "control_response", "response": {
                    "subtype": "success", "request_id": "wm-1", "response": {
                        "current_permission_mode": "default",
                        "models": [{ "value": "haiku", "supportsAutoMode": false }]
                    }
                }
            }),
        );
        assert_eq!(snapshot.controls.mode.as_deref(), Some("default"));
        assert!(snapshot.controls.modes.iter().all(|m| m.id != "auto"));
        assert!(snapshot
            .controls
            .modes
            .iter()
            .any(|m| m.id == "bypassPermissions"));
        assert!(provider
            .configure(
                &ChatSetting::Mode("auto".into()),
                &mut ProviderOutput::default()
            )
            .is_err());
    }

    #[test]
    fn todo_writes_update_the_pinned_list_instead_of_the_transcript() {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "t1", "name": "TodoWrite", "input": { "todos": [
                    { "content": "Read", "status": "completed", "activeForm": "Reading" },
                    { "content": "Edit", "status": "in_progress", "activeForm": "Editing" },
                ] } },
            ] } }),
        );
        assert!(snapshot.items.is_empty());
        let statuses: Vec<_> = snapshot
            .controls
            .todos
            .iter()
            .map(|t| t.status.as_str())
            .collect();
        assert_eq!(statuses, ["completed", "inProgress"]);
    }

    #[test]
    fn plans_are_kept_in_the_transcript_as_markdown() {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "t1", "name": "ExitPlanMode", "input": { "plan": "# Plan\n\n1. Ship" } },
            ] } }),
        );
        let item = &snapshot.items[0];
        assert_eq!(item.kind, ItemKind::Notice);
        assert_eq!(item.title.as_deref(), Some("Plan"));
        assert_eq!(item.text, "# Plan\n\n1. Ship");
    }

    #[test]
    fn approving_a_plan_leaves_plan_mode() {
        let (mut provider, mut snapshot) = initialized();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_request", "request_id": "p1", "request": {
                "subtype": "can_use_tool", "tool_name": "ExitPlanMode", "input": { "plan": "1. Add CHANGELOG.md" },
            } }),
        );
        assert_eq!(snapshot.pending[0].title, "Claude's plan is ready");
        assert_eq!(
            snapshot.pending[0].detail.as_deref(),
            Some("1. Add CHANGELOG.md")
        );
        let mut out = ProviderOutput::default();
        let approve = ChatResponse {
            decision: Some("allow".into()),
            ..Default::default()
        };
        provider
            .respond("p1", &approve, &snapshot, &mut out)
            .unwrap();
        for event in &out.events {
            snapshot.apply(event);
        }
        assert_eq!(snapshot.controls.mode.as_deref(), Some("default"));
        assert_eq!(
            written(&out)[0]["response"]["response"]["behavior"],
            "allow"
        );
    }

    #[test]
    fn rejecting_with_feedback_keeps_the_turn_running_unless_stopped() {
        for (decision, interrupt) in [("deny", false), ("denyAndStop", true)] {
            let (mut provider, mut snapshot) = started();
            feed(
                &mut provider,
                &mut snapshot,
                json!({
                    "type": "control_request", "request_id": "r", "request": {
                        "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "rm x" }
                    }
                }),
            );
            let mut out = ProviderOutput::default();
            provider
                .respond(
                    "r",
                    &ChatResponse {
                        decision: Some(decision.into()),
                        message: Some("  Archive it instead.  ".into()),
                        ..Default::default()
                    },
                    &snapshot,
                    &mut out,
                )
                .unwrap();
            let reply = &written(&out)[0]["response"]["response"];
            assert_eq!(reply["behavior"], "deny");
            assert_eq!(reply["message"], "Archive it instead.");
            assert_eq!(reply["interrupt"].as_bool().unwrap_or(false), interrupt);
            assert!(!out.completes_turn);
        }
    }

    #[test]
    fn approving_an_edited_plan_preserves_other_inputs_and_updates_the_transcript() {
        let (mut provider, mut snapshot) = initialized();
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "type": "assistant", "message": { "id": "m", "content": [{
                    "type": "tool_use", "id": "t", "name": "ExitPlanMode", "input": { "plan": "Original" }
                }] }
            }),
        );
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "type": "control_request", "request_id": "p", "request": {
                    "subtype": "can_use_tool", "tool_name": "ExitPlanMode",
                    "input": { "plan": "Original", "allowedPrompts": [{ "tool": "Bash", "prompt": "run tests" }] }
                }
            }),
        );
        assert!(matches!(
            snapshot.pending[0].kind,
            PendingKind::Approval {
                feedback: true,
                editable_plan: true,
                ..
            }
        ));
        let mut out = ProviderOutput::default();
        provider
            .respond(
                "p",
                &ChatResponse {
                    decision: Some("allow".into()),
                    plan: Some("# Revised\n\n1. Test first".into()),
                    ..Default::default()
                },
                &snapshot,
                &mut out,
            )
            .unwrap();
        let reply = &written(&out)[0]["response"]["response"];
        assert_eq!(reply["updatedInput"]["plan"], "# Revised\n\n1. Test first");
        assert_eq!(
            reply["updatedInput"]["allowedPrompts"][0]["prompt"],
            "run tests"
        );
        for event in &out.events {
            snapshot.apply(event);
        }
        assert_eq!(
            snapshot.item("t").unwrap().text,
            "# Revised\n\n1. Test first"
        );
        assert!(snapshot.pending.is_empty());
    }

    #[test]
    fn an_empty_edited_plan_can_be_retried() {
        let (mut provider, mut snapshot) = initialized();
        feed(
            &mut provider,
            &mut snapshot,
            json!({
                "type": "control_request", "request_id": "p", "request": {
                    "subtype": "can_use_tool", "tool_name": "ExitPlanMode", "input": { "plan": "Original" }
                }
            }),
        );
        let mut out = ProviderOutput::default();
        assert!(provider
            .respond(
                "p",
                &ChatResponse {
                    decision: Some("allow".into()),
                    plan: Some(" \n ".into()),
                    ..Default::default()
                },
                &snapshot,
                &mut out
            )
            .is_err());
        assert!(out.writes.is_empty());
        provider
            .respond(
                "p",
                &ChatResponse {
                    decision: Some("allow".into()),
                    ..Default::default()
                },
                &snapshot,
                &mut out,
            )
            .unwrap();
        assert_eq!(
            written(&out)[0]["response"]["response"]["updatedInput"]["plan"],
            "Original"
        );
    }

    fn answer(
        provider: &mut ClaudeProvider,
        snapshot: &mut ChatSnapshot,
        out: &ProviderOutput,
        subtype: &str,
        reply: Value,
    ) {
        let request = written(out)
            .into_iter()
            .find(|w| w["request"]["subtype"] == subtype)
            .unwrap_or_else(|| panic!("no {subtype} in {:?}", out.writes));
        let mut response = reply;
        response["request_id"] = request["request_id"].clone();
        feed(
            provider,
            snapshot,
            json!({ "type": "control_response", "response": response }),
        );
    }

    #[test]
    fn only_a_subscription_caches_prompts_long_enough_to_compact_idle_chats() {
        let (mut provider, mut snapshot) = started();
        assert_eq!(provider.prompt_cache_ttl(), None);
        let mut start = ProviderOutput::default();
        provider.start(&mut start);
        answer(
            &mut provider,
            &mut snapshot,
            &start,
            "initialize",
            json!({ "subtype": "success", "response": {
            "account": { "email": "a@b.c", "subscriptionType": "Claude Max" },
        } }),
        );
        assert_eq!(provider.prompt_cache_ttl(), Some(SUBSCRIPTION_CACHE_TTL));
    }

    #[test]
    fn status_reports_plan_windows_and_session_cost() {
        let (mut provider, mut snapshot) = started();
        let mut start = ProviderOutput::default();
        provider.start(&mut start);
        answer(
            &mut provider,
            &mut snapshot,
            &start,
            "initialize",
            json!({ "subtype": "success", "response": {
            "account": { "email": "a@b.c", "subscriptionType": "Claude Team" },
        } }),
        );
        assert_eq!(
            commands(
                &json!([{ "name": "usage" }, { "name": "status" }]),
                &Value::Null
            )
            .iter()
            .filter(|c| c.action == CommandAction::Status)
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
            ["status", "usage"]
        );
        assert_eq!(snapshot.controls.usage, None);

        let mut out = ProviderOutput::default();
        provider.refresh_usage(&mut out).unwrap();
        answer(
            &mut provider,
            &mut snapshot,
            &out,
            "get_usage",
            json!({ "subtype": "success", "response": {
            "rate_limits": {
                "five_hour": { "utilization": 25, "resets_at": "2026-09-30T23:10:00.399116+00:00" },
                "seven_day": { "utilization": 46.5, "resets_at": "2026-10-04T12:00:00+02:00" },
                "seven_day_opus": null,
            },
        } }),
        );
        answer(
            &mut provider,
            &mut snapshot,
            &out,
            "get_session_cost",
            json!({ "subtype": "success", "response": { "text": "Total cost: $0.10" } }),
        );
        let usage = snapshot.controls.usage.clone().unwrap();
        assert!(usage.supported);
        assert_eq!(usage.plan.as_deref(), Some("Claude Team"));
        assert_eq!(usage.account.as_deref(), Some("a@b.c"));
        assert_eq!(usage.session.as_deref(), Some("Total cost: $0.10"));
        assert_eq!(
            usage.windows,
            vec![
                UsageWindow {
                    id: "five_hour".into(),
                    label: "5-hour limit".into(),
                    used_percent: 25.0,
                    resets_at: Some(1_790_809_800)
                },
                UsageWindow {
                    id: "seven_day".into(),
                    label: "Weekly limit".into(),
                    used_percent: 46.5,
                    resets_at: Some(1_791_108_000)
                },
            ]
        );

        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "allowed" } }),
        );
        assert_eq!(written(&out)[0]["request"]["subtype"], "get_usage");
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "rate_limit_event" }),
        );
        assert!(out.writes.is_empty());
    }

    #[test]
    fn other_usage_errors_keep_support_and_show_the_error() {
        let (mut provider, mut snapshot) = started();
        let mut out = ProviderOutput::default();
        provider.refresh_usage(&mut out).unwrap();
        let mut again = ProviderOutput::default();
        provider.request_usage(&mut again);
        assert!(again.writes.is_empty());
        answer(
            &mut provider,
            &mut snapshot,
            &out,
            "get_usage",
            json!({ "subtype": "error", "error": "Network down" }),
        );
        let usage = snapshot.controls.usage.clone().unwrap();
        assert_eq!(usage.error.as_deref(), Some("Network down"));
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "rate_limit_event" }),
        );
        assert_eq!(written(&out)[0]["request"]["subtype"], "get_usage");
    }

    #[test]
    fn status_is_unsupported_when_the_cli_rejects_get_usage() {
        let (mut provider, mut snapshot) = started();
        let mut out = ProviderOutput::default();
        provider.refresh_usage(&mut out).unwrap();
        answer(
            &mut provider,
            &mut snapshot,
            &out,
            "get_usage",
            json!({ "subtype": "error", "error": "Unsupported control request" }),
        );
        assert_eq!(
            snapshot.controls.usage.as_ref().map(|u| u.supported),
            Some(false)
        );
        let out = feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "rate_limit_event" }),
        );
        assert!(out.writes.is_empty());
    }

    fn reply(
        provider: &mut ClaudeProvider,
        snapshot: &mut ChatSnapshot,
        out: &ProviderOutput,
        subtype: &str,
        reply: Value,
    ) -> ProviderOutput {
        let request = written(out)
            .into_iter()
            .find(|w| w["request"]["subtype"] == subtype)
            .unwrap_or_else(|| panic!("no {subtype} in {:?}", out.writes));
        let mut response = reply;
        response["request_id"] = request["request_id"].clone();
        feed(
            provider,
            snapshot,
            json!({ "type": "control_response", "response": response }),
        )
    }

    fn configure_mcp(provider: &mut ClaudeProvider, setting: ChatSetting) -> ProviderOutput {
        let mut out = ProviderOutput::default();
        provider.configure(&setting, &mut out).unwrap();
        out
    }

    fn mcp_server(server: &str, action: McpAction) -> ChatSetting {
        ChatSetting::McpServer(McpSetting {
            server: server.into(),
            action,
        })
    }

    #[test]
    fn mcp_command_opens_the_dialog_and_lists_servers() {
        let (mut provider, mut snapshot) = started();
        feed(
            &mut provider,
            &mut snapshot,
            json!({ "type": "control_response", "response": { "subtype": "success", "request_id": "wm-1", "response": {
                "commands": [{ "name": "mcp", "description": "Manage MCP servers", "argumentHint": "[enable|disable <server>]" }],
            } } }),
        );
        assert!(snapshot
            .controls
            .commands
            .iter()
            .any(|command| command.name == "mcp"
                && command.action == CommandAction::Mcp
                && command.argument_hint.is_none()));
        let out = configure_mcp(&mut provider, ChatSetting::Mcp);
        assert!(configure_mcp(&mut provider, ChatSetting::Mcp)
            .writes
            .is_empty());
        reply(
            &mut provider,
            &mut snapshot,
            &out,
            "mcp_status",
            json!({ "subtype": "success", "response": { "mcpServers": [
                { "name": "linear", "status": "connected", "scope": "user", "tools": [{ "name": "search" }] },
                { "name": "docs", "status": "needs-auth", "scope": "claudeai" },
            ] } }),
        );
        let mcp = snapshot.controls.mcp.as_ref().unwrap();
        assert!(!mcp.loading && !mcp.reconnects_all);
        assert_eq!(mcp.servers.len(), 2);
        assert!(!out.starts_turn);
        assert!(provider
            .configure(
                &ChatSetting::McpReconnectAll,
                &mut ProviderOutput::default()
            )
            .is_err());
    }

    #[test]
    fn mcp_changes_refresh_the_list_and_show_errors() {
        let (mut provider, mut snapshot) = initialized();
        for (action, subtype, enabled) in [
            (McpAction::Reconnect, "mcp_reconnect", Value::Null),
            (McpAction::Disable, "mcp_toggle", json!(false)),
            (McpAction::Enable, "mcp_toggle", json!(true)),
        ] {
            let out = configure_mcp(&mut provider, mcp_server("linear", action));
            let request = &written(&out)[0]["request"];
            assert_eq!(request["subtype"], subtype);
            assert_eq!(request["serverName"], "linear");
            assert_eq!(request["enabled"], enabled);
            let changed = reply(
                &mut provider,
                &mut snapshot,
                &out,
                subtype,
                json!({ "subtype": "success", "response": {} }),
            );
            assert_eq!(written(&changed)[0]["request"]["subtype"], "mcp_status");
        }
        let out = configure_mcp(&mut provider, mcp_server("local", McpAction::Reconnect));
        reply(
            &mut provider,
            &mut snapshot,
            &out,
            "mcp_reconnect",
            json!({ "subtype": "error", "error": "ECONNREFUSED" }),
        );
        let mcp = snapshot.controls.mcp.as_ref().unwrap();
        assert_eq!(mcp.error.as_deref(), Some("ECONNREFUSED"));
        assert!(!mcp.loading);
        assert_eq!(snapshot.status, ChatStatus::Idle);
    }

    #[test]
    fn mcp_sign_in_shows_the_page_the_cli_returns() {
        let (mut provider, mut snapshot) = initialized();
        let out = configure_mcp(&mut provider, mcp_server("docs", McpAction::SignIn));
        assert_eq!(written(&out)[0]["request"]["serverName"], "docs");
        reply(
            &mut provider,
            &mut snapshot,
            &out,
            "mcp_authenticate",
            json!({ "subtype": "success", "response": { "authUrl": "https://auth.example/start", "requiresUserAction": true } }),
        );
        let mcp = snapshot.controls.mcp.as_ref().unwrap();
        assert_eq!(
            mcp.sign_in,
            Some(McpSignIn {
                server: "docs".into(),
                url: "https://auth.example/start".into()
            })
        );
        assert!(!mcp.loading);
        let out = configure_mcp(&mut provider, mcp_server("docs", McpAction::SignIn));
        assert!(snapshot_sign_in_cleared(&out));
        let done = reply(
            &mut provider,
            &mut snapshot,
            &out,
            "mcp_authenticate",
            json!({ "subtype": "success", "response": { "requiresUserAction": false } }),
        );
        assert_eq!(written(&done)[0]["request"]["subtype"], "mcp_status");
    }

    fn snapshot_sign_in_cleared(out: &ProviderOutput) -> bool {
        out.events.iter().any(|event| {
            matches!(event, ChatEvent::Controls { controls } if controls.mcp.as_ref().is_some_and(|mcp| mcp.sign_in.is_none() && mcp.loading))
        })
    }
}
