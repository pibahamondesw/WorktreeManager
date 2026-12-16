//! Any agent that speaks the Agent Client Protocol (JSON-RPC over stdio): initialize →
//! session/new|load|resume → session/prompt, with session updates folded into the transcript.
//! Nothing here is specific to one agent; adapters add what ACP lacks through `AcpHooks`.

mod config;
#[cfg(test)]
mod tests;
mod transcript;

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use serde_json::{json, Value};

use super::model::*;
use super::preferences::ModelSelection;
use super::sent_images;
use crate::commands::agents::permission::PendingDefault;
use config::AgentConfig;
pub use transcript::replayed_items;
use transcript::Transcript;

const PROTOCOL_VERSION: u64 = 1;
const METHOD_NOT_FOUND: i64 = -32601;
const NOT_READY: &str = "The agent is not ready yet";

/// What an adapter adds for an agent whose ACP stream lacks it.
pub trait AcpHooks: Send {
    /// The id the agent's history gives the user message of the turn that just ended in
    /// `session_id`, for agents that only send it when they replay a conversation. Without it a
    /// resumed conversation cannot rewind to the messages sent before it was resumed.
    fn last_user_message_id(&self, session_id: &str) -> Option<String>;
}

enum Call {
    Initialize,
    OpenSession,
    Prompt(Turn),
    /// Carries the mode an older-API agent switches to.
    Configure(Option<String>),
}

struct Turn {
    item: String,
    started: Instant,
}

struct Queued {
    item: ChatItem,
    prompt: Vec<Value>,
}

#[derive(Default)]
struct AgentCapabilities {
    load: bool,
    resume: bool,
    images: bool,
}

pub struct AcpProvider {
    cwd: String,
    resume: Option<String>,
    pinned: bool,
    hooks: Option<Box<dyn AcpHooks>>,
    next_id: u64,
    calls: HashMap<u64, Call>,
    capabilities: AgentCapabilities,
    session_id: Option<String>,
    /// The history `session/load` replays, held until the load completes.
    replaying: bool,
    transcript: Transcript,
    busy: bool,
    queued: VecDeque<Queued>,
    context: Vec<String>,
    config: AgentConfig,
    agent_commands: Vec<CommandOption>,
    controls: ChatControls,
    selection: Option<ModelSelection>,
    errors: u64,
}

impl AcpProvider {
    pub fn new(cwd: String, resume: Option<String>) -> Self {
        Self {
            cwd,
            resume,
            pinned: false,
            hooks: None,
            next_id: 0,
            calls: HashMap::new(),
            capabilities: AgentCapabilities::default(),
            session_id: None,
            replaying: false,
            transcript: Transcript::default(),
            busy: false,
            queued: VecDeque::new(),
            context: Vec::new(),
            config: AgentConfig::default(),
            agent_commands: Vec::new(),
            controls: ChatControls::default(),
            selection: None,
            errors: 0,
        }
    }

    /// A conversation the user picked fails instead of starting a new one when it can't resume.
    pub fn pinned(mut self) -> Self {
        self.pinned = true;
        self
    }

    /// Sends `handoff` ahead of the first message: the digest of the conversation it continues.
    pub fn continuing(mut self, handoff: Option<String>) -> Self {
        self.context.extend(handoff);
        self
    }

    pub fn with_hooks(mut self, hooks: Box<dyn AcpHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }

    fn call(&mut self, out: &mut ProviderOutput, call: Call, method: &str, params: Value) {
        self.next_id += 1;
        self.calls.insert(self.next_id, call);
        out.write(
            json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params }),
        );
    }

    fn error_item(&mut self, message: impl Into<String>) -> ChatItem {
        self.errors += 1;
        ChatItem::new(format!("error-{}", self.errors), ItemKind::Error, message)
    }

    fn adopt_capabilities(&mut self, result: &Value) {
        let agent = &result["agentCapabilities"];
        self.capabilities = AgentCapabilities {
            load: agent["loadSession"] == true,
            resume: agent["sessionCapabilities"]["resume"].is_object(),
            images: agent["promptCapabilities"]["image"] == true,
        };
    }

    fn open_session(&mut self, out: &mut ProviderOutput) {
        let cwd = self.cwd.clone();
        match self.resume.take() {
            Some(id) if self.capabilities.load => {
                self.replaying = true;
                self.session_id = Some(id.clone());
                let params = json!({ "sessionId": id, "cwd": cwd, "mcpServers": [] });
                self.call(out, Call::OpenSession, "session/load", params);
            }
            Some(id) if self.capabilities.resume => {
                self.session_id = Some(id.clone());
                let params = json!({ "sessionId": id, "cwd": cwd, "mcpServers": [] });
                self.call(out, Call::OpenSession, "session/resume", params);
            }
            Some(_) if self.pinned => fail(out, "This agent cannot resume conversations".into()),
            _ => {
                let params = json!({ "cwd": cwd, "mcpServers": [] });
                self.call(out, Call::OpenSession, "session/new", params);
            }
        }
    }

    fn adopt_session(&mut self, result: &Value, out: &mut ProviderOutput) {
        if let Some(id) = result["sessionId"].as_str() {
            self.session_id = Some(id.to_string());
        }
        out.conversation = self.session_id.clone();
        if std::mem::take(&mut self.replaying) {
            self.transcript.close();
            out.event(ChatEvent::Items {
                items: self.transcript.take_items(),
            });
        }
        self.config.adopt(result);
        self.publish(out);
        out.status(ChatStatus::Idle);
        self.apply_selection(out);
    }

    fn failed_session(&mut self, message: String, out: &mut ProviderOutput) {
        let resumed = self.session_id.take().is_some();
        self.replaying = false;
        self.transcript.take_items();
        if resumed && !self.pinned {
            let params = json!({ "cwd": self.cwd.clone(), "mcpServers": [] });
            self.call(out, Call::OpenSession, "session/new", params);
            return;
        }
        fail(out, message);
    }

    /// Applies the model and effort the user last picked, once the agent offers them.
    fn apply_selection(&mut self, out: &mut ProviderOutput) {
        let Some(selection) = self.selection.take() else {
            return;
        };
        let differs = |current: &Option<String>, wanted: &String| current.as_ref() != Some(wanted);
        let model = selection
            .model
            .filter(|model| differs(&self.controls.model, model))
            .map(ChatSetting::Model)
            .filter(|setting| self.config.offers(setting));
        let effort = selection
            .effort
            .filter(|effort| differs(&self.controls.effort, effort));
        if let Some(model) = model {
            self.selection = Some(ModelSelection {
                model: None,
                effort,
            });
            let _ = self.configure(&model, out);
        } else if let Some(effort) = effort.map(ChatSetting::Effort) {
            let _ = self.configure(&effort, out);
        }
    }

    fn publish(&mut self, out: &mut ProviderOutput) {
        self.config
            .apply(&mut self.controls, self.capabilities.images);
        let mut commands = vec![CommandOption::new(
            "clear",
            "Start a new conversation",
            CommandAction::Clear,
        )];
        if !self.controls.models.is_empty() {
            commands.push(CommandOption::new(
                "model",
                "Choose the model",
                CommandAction::Model,
            ));
        }
        if !self.controls.efforts().is_empty() {
            commands.push(CommandOption::new(
                "effort",
                "Choose the reasoning effort",
                CommandAction::Effort,
            ));
        }
        commands.extend(self.agent_commands.iter().cloned());
        self.controls.commands = commands;
        out.controls(&self.controls);
    }

    fn begin_turn(&mut self, item: ChatItem, prompt: Vec<Value>, out: &mut ProviderOutput) {
        let params = json!({ "sessionId": self.session_id, "prompt": prompt });
        let turn = Turn {
            item: item.id.clone(),
            started: Instant::now(),
        };
        self.call(out, Call::Prompt(turn), "session/prompt", params);
        self.busy = true;
        self.transcript.clear();
        out.upsert(item);
        out.starts_turn = true;
        out.status(ChatStatus::Busy);
    }

    fn end_turn(&mut self, turn: Turn, message: &Value, out: &mut ProviderOutput) {
        self.busy = false;
        out.events.extend(self.transcript.close());
        let result = &message["result"];
        match (
            message["error"]["message"].as_str(),
            result["stopReason"].as_str(),
        ) {
            (Some(error), _) => {
                let item = self.error_item(error);
                out.upsert(item);
            }
            (None, Some("cancelled")) => {
                out.interrupted = true;
                out.upsert(ChatItem::interrupted(format!("interrupted-{}", turn.item)));
            }
            (None, Some(reason @ ("max_tokens" | "max_turn_requests" | "refusal"))) => {
                let item = self.error_item(stop_message(reason));
                out.upsert(item);
            }
            _ => {}
        }
        if !message["result"].is_null() {
            self.bind_agent_id(&turn.item, out);
        }
        let duration_ms = turn.started.elapsed().as_millis() as u64;
        out.upsert(ChatItem::turn_summary(Some(duration_ms), None).unwrap());
        out.completes_turn = true;
        match self.queued.pop_front() {
            Some(next) => {
                out.event(ChatEvent::Remove {
                    id: next.item.id.clone(),
                });
                let item = ChatItem {
                    status: None,
                    ..next.item
                };
                self.begin_turn(item, next.prompt, out);
            }
            None => out.status(ChatStatus::Idle),
        }
    }

    /// A turn that stored no message, like a cancelled one, leaves the hook naming an earlier
    /// message, whose checkpoints must stay its own.
    fn bind_agent_id(&mut self, item: &str, out: &mut ProviderOutput) {
        let (Some(hooks), Some(session)) = (&self.hooks, &self.session_id) else {
            return;
        };
        let agent_id = hooks.last_user_message_id(session);
        if let Some(agent_id) = agent_id.filter(|id| self.transcript.claim(id)) {
            out.agent_ids.push((item.to_string(), agent_id));
        }
    }

    fn handle_response(&mut self, call: Call, message: &Value, out: &mut ProviderOutput) {
        let error = message["error"]["message"].as_str().map(String::from);
        let result = &message["result"];
        match (call, error) {
            (Call::Initialize, Some(error)) => fail(out, error),
            (Call::Initialize, None) => {
                self.adopt_capabilities(result);
                self.open_session(out);
            }
            (Call::OpenSession, Some(error)) => self.failed_session(error, out),
            (Call::OpenSession, None) => self.adopt_session(result, out),
            (Call::Prompt(turn), _) => self.end_turn(turn, message, out),
            (Call::Configure(_), Some(error)) => {
                let item = self.error_item(error);
                out.upsert(item);
            }
            (Call::Configure(mode), None) => {
                if let Some(mode) = mode {
                    self.config.adopt_mode(&mode);
                }
                self.config.adopt(result);
                self.publish(out);
                self.apply_selection(out);
            }
        }
    }

    fn handle_update(&mut self, update: &Value, out: &mut ProviderOutput) {
        let events = match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") if self.replaying => self.transcript.user_chunk(update),
            Some("agent_message_chunk") => self.transcript.agent_chunk(update, ItemKind::Assistant),
            Some("agent_thought_chunk") => self.transcript.agent_chunk(update, ItemKind::Reasoning),
            Some("tool_call" | "tool_call_update") => {
                let events = self.transcript.tool_call(update);
                let id = update["toolCallId"].as_str().unwrap_or_default();
                if let Some(todos) = self.transcript.todos(id).filter(|_| !self.replaying) {
                    self.controls.todos = todos;
                    out.controls(&self.controls);
                }
                events
            }
            Some("plan") => {
                self.controls.todos = transcript::todos(&update["entries"]);
                out.controls(&self.controls);
                Vec::new()
            }
            Some("available_commands_update") => {
                self.agent_commands = agent_commands(&update["availableCommands"]);
                self.publish(out);
                Vec::new()
            }
            Some("usage_update") => {
                if let (Some(used), Some(max)) = (update["used"].as_u64(), update["size"].as_u64())
                {
                    self.controls.context = Some(ContextUsage { used, max });
                    out.controls(&self.controls);
                }
                Vec::new()
            }
            Some("current_mode_update") => {
                self.config
                    .adopt_mode(update["currentModeId"].as_str().unwrap_or_default());
                self.publish(out);
                Vec::new()
            }
            Some("config_option_update") => {
                self.config.adopt(update);
                self.publish(out);
                Vec::new()
            }
            _ => Vec::new(),
        };
        if !self.replaying {
            out.events.extend(events);
        }
    }

    fn user_message(&mut self, text: &str, images: &[ChatImage]) -> Result<Queued, String> {
        if !images.is_empty() && !self.capabilities.images {
            return Err("This agent does not accept images".into());
        }
        let mut prompt: Vec<Value> = std::mem::take(&mut self.context)
            .into_iter()
            .map(|context| json!({ "type": "text", "text": context }))
            .collect();
        prompt.push(json!({ "type": "text", "text": text }));
        prompt.extend(images.iter().map(
            |image| json!({ "type": "image", "mimeType": image.media_type, "data": image.data }),
        ));
        let saved = sent_images::store_all(images);
        let id = uuid::Uuid::new_v4().to_string();
        let item = ChatItem::new(
            id,
            ItemKind::User,
            user_display_text(text, images.len() - saved.len()),
        )
        .with_images(&saved);
        Ok(Queued { item, prompt })
    }
}

impl ChatProvider for AcpProvider {
    fn restore_selection(&mut self, selection: ModelSelection) {
        self.selection = Some(selection);
    }

    fn start(&mut self, out: &mut ProviderOutput) {
        self.call(out, Call::Initialize, "initialize", initialize_params());
    }

    fn handle_line(&mut self, line: &str, _snapshot: &ChatSnapshot, out: &mut ProviderOutput) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let method = message["method"].as_str();
        match (message["id"].as_u64(), method) {
            (_, Some("session/update")) => {
                if message["params"]["sessionId"].as_str() == self.session_id.as_deref() {
                    self.handle_update(&message["params"]["update"], out);
                }
            }
            (_, Some(_)) if !message["id"].is_null() => out.write(json!({
                "jsonrpc": "2.0",
                "id": message["id"],
                "error": { "code": METHOD_NOT_FOUND, "message": "Method not supported by this client" },
            })),
            (Some(id), None) => {
                if let Some(call) = self.calls.remove(&id) {
                    self.handle_response(call, &message, out);
                }
            }
            _ => {}
        }
    }

    fn send(
        &mut self,
        text: &str,
        images: &[ChatImage],
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        if self.session_id.is_none() || self.replaying {
            return Err(NOT_READY.into());
        }
        let message = self.user_message(text, images)?;
        if self.busy {
            out.upsert(message.item.clone().with_status(QUEUED));
            self.queued.push_back(message);
        } else {
            self.begin_turn(message.item, message.prompt, out);
        }
        Ok(())
    }

    fn unqueue(&mut self, item_id: &str, out: &mut ProviderOutput) -> Result<(), String> {
        let index = self
            .queued
            .iter()
            .position(|queued| queued.item.id == item_id)
            .ok_or("That message is no longer queued")?;
        self.queued.remove(index);
        out.event(ChatEvent::Remove { id: item_id.into() });
        Ok(())
    }

    fn interrupt(&mut self, out: &mut ProviderOutput) {
        if self.busy {
            out.write(json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": self.session_id },
            }));
        }
    }

    fn add_context(&mut self, context: String) {
        self.context.push(context);
    }

    fn configure(&mut self, setting: &ChatSetting, out: &mut ProviderOutput) -> Result<(), String> {
        let session = self.session_id.clone().ok_or(NOT_READY)?;
        let change = self.config.change(&session, setting)?;
        self.call(
            out,
            Call::Configure(change.mode),
            change.method,
            change.params,
        );
        Ok(())
    }

    fn compact(&mut self, _: Option<&str>, _: &mut ProviderOutput) -> Result<(), String> {
        Err("This agent cannot compact the conversation".into())
    }

    fn refresh_usage(&mut self, out: &mut ProviderOutput) -> Result<(), String> {
        self.controls.usage = Some(PlanUsage::default());
        out.controls(&self.controls);
        Ok(())
    }

    fn respond(
        &mut self,
        _: &str,
        _: &ChatResponse,
        _: &ChatSnapshot,
        _: &mut ProviderOutput,
    ) -> Result<(), String> {
        Err("That request is no longer pending".into())
    }

    fn unattended_response(&self, _: PendingDefault) -> ChatResponse {
        ChatResponse::default()
    }
}

pub fn initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        },
    })
}

fn fail(out: &mut ProviderOutput, message: String) {
    out.status(ChatStatus::Failed { message });
}

fn stop_message(reason: &str) -> &'static str {
    match reason {
        "max_tokens" => "The agent stopped: it reached its output token limit",
        "max_turn_requests" => "The agent stopped: it reached its request limit for one turn",
        _ => "The agent refused to continue",
    }
}

fn agent_commands(commands: &Value) -> Vec<CommandOption> {
    commands
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|command| {
            let name = command["name"].as_str()?;
            let mut option = CommandOption::new(
                name,
                command["description"].as_str().unwrap_or_default(),
                CommandAction::Insert {
                    text: format!("/{name} "),
                },
            );
            option.argument_hint = command["input"]["hint"].as_str().map(String::from);
            Some(option)
        })
        .collect()
}
