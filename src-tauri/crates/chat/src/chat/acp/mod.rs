//! Any agent that speaks the Agent Client Protocol (JSON-RPC over stdio): initialize →
//! session/new|load|resume → session/prompt, with session updates folded into the transcript.
//! Nothing here is specific to one agent; adapters add what ACP lacks through `AcpHooks`.

mod config;
mod output;
mod permissions;
#[cfg(test)]
mod tests;
mod transcript;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use serde_json::{json, Value};

use super::model::*;
use super::preferences::{ModelSelection, StartKind, StartSelection, StartSetting};
use super::sent_images;
use crate::agents::permission::PendingDefault;
use config::AgentConfig;
use output::HeldOutput;
use permissions::{Ask, Asked, Asker};
pub use transcript::replayed_items;
use transcript::Transcript;
use wtm_base::agent_session::BlockKind;

const PROTOCOL_VERSION: u64 = 1;
const METHOD_NOT_FOUND: i64 = -32601;
const AUTH_REQUIRED: i64 = -32000;
const USAGE_LIMITS: [&str; 7] = [
    "usage limit",
    "usage-exhausted",
    "rate limit",
    "insufficient credits",
    "insufficient balance",
    "insufficient_quota",
    "exceeded your current quota",
];
const SIGNED_OUT: [&str; 4] = [
    "invalid api key",
    "incorrect api key",
    "unauthorized",
    "authentication required",
];
const NOT_READY: &str = "The agent is not ready yet";
const COMPACTED: &str = "Context compacted";

/// What an adapter adds for an agent whose ACP stream lacks it.
pub trait AcpHooks: Send {
    /// The id the agent's history gives the user message of the turn that just ended in
    /// `session_id`, for agents that only send it when they replay a conversation. Without it a
    /// resumed conversation cannot rewind to the messages sent before it was resumed.
    fn last_user_message_id(&self, session_id: &str) -> Option<String>;
    /// The id of the turn's user message in the agent's `session/prompt` result, for agents that
    /// name it there; it wins over `last_user_message_id`.
    fn prompt_message_id(&self, _result: &Value) -> Option<String> {
        None
    }
    /// What the user does to sign the agent in, added to the error of a session it refused for
    /// lack of authentication.
    fn sign_in_hint(&self) -> Option<&'static str> {
        None
    }
    /// The prompt that has the agent summarize the conversation, for agents that compact through
    /// a command they do not list.
    fn compact_command(&self) -> Option<&'static str> {
        None
    }
    /// The messages of `session_id` that summarize the conversation before them, which a replay
    /// sends as plain agent text.
    fn summaries(&self, _session_id: &str) -> HashSet<String> {
        HashSet::new()
    }
    /// Renames the conversation `session_id`, which this session holds.
    fn rename(&self, _session_id: &str, _title: &str) -> Result<(), String> {
        Err("This agent cannot rename a running conversation".into())
    }
    /// Prepares `session_id` before its first message, such as applying the session's
    /// permissions; an error fails the session instead of running it without them.
    fn session_opened(&mut self, _session_id: &str) -> Result<(), String> {
        Ok(())
    }
    /// Reads a notification that is the agent's own, not part of ACP.
    fn notified(&mut self, _params: &Value) {}
    /// Work the agent goes on with between turns, for agents that have any.
    fn works_between_turns(&self) -> bool {
        false
    }
    /// Starts watching `session_id` for requests the agent raises outside ACP, such as approvals
    /// its subagents ask for; `wake` tells the provider to collect them with `requests`.
    fn watch(&mut self, _session_id: &str, _wake: Wake) {}
    fn requests(&mut self) -> Vec<HookRequest> {
        Vec::new()
    }
    /// Answers a request from `requests`. Called with the session locked, so it must not block.
    fn answer(&mut self, _id: &str, _answer: HookAnswer) {}
}

/// Asks the provider to collect its hooks' requests, from any thread.
#[derive(Clone)]
pub struct Wake(Sender<()>);

impl Wake {
    pub fn wake(&self) {
        let _ = self.0.send(());
    }
}

pub enum HookRequest {
    /// `request` has the shape of ACP `session/request_permission` params.
    Permission { id: String, request: Value },
    Question {
        id: String,
        questions: Vec<Question>,
    },
    /// The agent settled a request it raised without the user, such as a reject that also
    /// rejected the session's other requests.
    Withdrawn { id: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum HookAnswer {
    /// The option the user picked; `None` when the request was cancelled.
    Permission(Option<String>),
    /// Answers keyed by question id; `None` when the user declined.
    Question(Option<HashMap<String, Vec<String>>>),
}

enum Call {
    Initialize,
    OpenSession,
    Prompt(Turn),
    /// Carries the mode an older-API agent switches to.
    Configure(Option<String>),
    /// Applies a setting the session starts with.
    StartWith(StartSetting),
}

struct Turn {
    item: String,
    started: Instant,
    compaction: bool,
    corrections: u8,
}

struct Queued {
    item: ChatItem,
    text: String,
    images: Vec<ChatImage>,
    context: Vec<String>,
    held: bool,
    compaction: bool,
    /// How many replies before it did not match the session's result schema.
    corrections: u8,
}

impl Queued {
    fn steered(&self) -> bool {
        self.item.status.as_deref() == Some(STEERED)
    }

    /// Context first, then the text and images; a steer that cut the previous turn also tells
    /// the agent, right before the text, to check what the cut left behind. A replay folds the
    /// note and the text into one message, after the context's rows.
    fn prompt(&self, after_steer: bool) -> Vec<Value> {
        let steer = (after_steer && self.steered() && !self.text.starts_with('/'))
            .then(|| STEER_CONTEXT.to_string());
        let text = |text: &String| json!({ "type": "text", "text": text });
        let mut prompt: Vec<Value> = self.context.iter().chain(&steer).map(text).collect();
        prompt.push(text(&self.text));
        prompt.extend(self.images.iter().map(
            |image| json!({ "type": "image", "mimeType": image.media_type, "data": image.data }),
        ));
        prompt
    }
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
    lasting_approvals: bool,
    hooks: Option<Box<dyn AcpHooks>>,
    wake: Option<Wake>,
    signals: Option<Receiver<()>>,
    next_id: u64,
    calls: HashMap<u64, Call>,
    capabilities: AgentCapabilities,
    session_id: Option<String>,
    /// The history `session/load` replays, held until the load completes.
    replaying: bool,
    transcript: Transcript,
    busy: bool,
    interrupting: bool,
    asked: HashMap<String, Asked>,
    compacting: bool,
    /// The agent's id for each message sent in this session, once its hook gave it.
    agent_ids: HashMap<String, String>,
    queued: VecDeque<Queued>,
    context: Vec<String>,
    config: AgentConfig,
    agent_commands: Vec<CommandOption>,
    controls: ChatControls,
    selection: StartSelection,
    errors: u64,
    output: Option<HeldOutput>,
    session_meta: Option<Value>,
}

impl AcpProvider {
    pub fn new(cwd: String, resume: Option<String>) -> Self {
        Self {
            cwd,
            resume,
            pinned: false,
            lasting_approvals: true,
            hooks: None,
            wake: None,
            signals: None,
            next_id: 0,
            calls: HashMap::new(),
            capabilities: AgentCapabilities::default(),
            session_id: None,
            replaying: false,
            transcript: Transcript::default(),
            busy: false,
            interrupting: false,
            asked: HashMap::new(),
            compacting: false,
            agent_ids: HashMap::new(),
            queued: VecDeque::new(),
            context: Vec::new(),
            config: AgentConfig::default(),
            agent_commands: Vec::new(),
            controls: ChatControls::default(),
            selection: StartSelection::default(),
            errors: 0,
            output: None,
            session_meta: None,
        }
    }

    /// A conversation picked by the user or with messages fails instead of starting a new one when it can't resume.
    pub fn pinned(mut self) -> Self {
        self.pinned = true;
        self
    }

    /// Requests offer no option that allows from then on, so answers cannot outlast the session's
    /// rules.
    pub fn without_lasting_approvals(mut self) -> Self {
        self.lasting_approvals = false;
        self
    }

    /// Sends `handoff` ahead of the first message: the digest of the conversation it continues.
    pub fn continuing(mut self, handoff: Option<String>) -> Self {
        self.context.extend(handoff);
        self
    }

    /// Holds the session's final replies to `schema`, for agents whose prompt cannot carry one.
    pub fn held_to(mut self, schema: Option<&Value>) -> Result<Self, String> {
        self.output = schema.map(HeldOutput::new).transpose()?;
        Ok(self)
    }

    /// Sends `meta` as the `_meta` of every request that opens the session, for agents that take
    /// per-session settings there.
    pub fn opened_with(mut self, meta: Value) -> Self {
        self.session_meta = Some(meta);
        self
    }

    fn session_params(&self, id: Option<&str>) -> Value {
        let mut params = json!({ "cwd": self.cwd.clone(), "mcpServers": [] });
        if let Some(id) = id {
            params["sessionId"] = json!(id);
        }
        if let Some(meta) = &self.session_meta {
            params["_meta"] = meta.clone();
        }
        params
    }

    pub fn with_hooks(mut self, hooks: Box<dyn AcpHooks>) -> Self {
        let (sender, signals) = mpsc::channel();
        self.hooks = Some(hooks);
        self.wake = Some(Wake(sender));
        self.signals = Some(signals);
        self
    }

    fn call(&mut self, out: &mut ProviderOutput, call: Call, method: &str, params: Value) {
        self.next_id += 1;
        self.calls.insert(self.next_id, call);
        out.write(
            json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params }),
        );
    }

    /// A replay repeats the notifications of work that ended with an earlier process.
    fn read_own_notification(&mut self, params: &Value) {
        if self.replaying || params["sessionId"].as_str() != self.session_id.as_deref() {
            return;
        }
        if let Some(hooks) = &mut self.hooks {
            hooks.notified(params);
        }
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
        match self.resume.take() {
            Some(id) if self.capabilities.load => {
                self.replaying = true;
                let params = self.session_params(Some(&id));
                self.session_id = Some(id);
                self.call(out, Call::OpenSession, "session/load", params);
            }
            Some(id) if self.capabilities.resume => {
                let params = self.session_params(Some(&id));
                self.session_id = Some(id);
                self.call(out, Call::OpenSession, "session/resume", params);
            }
            Some(_) if self.pinned => fail(out, "This agent cannot resume conversations".into()),
            _ => {
                let params = self.session_params(None);
                self.call(out, Call::OpenSession, "session/new", params);
            }
        }
    }

    fn adopt_session(&mut self, result: &Value, out: &mut ProviderOutput) {
        let resumed = self.session_id.is_some();
        if let Some(id) = result["sessionId"].as_str() {
            self.session_id = Some(id.to_string());
        }
        if let (Some(hooks), Some(session)) = (&mut self.hooks, &self.session_id) {
            if let Err(message) = hooks.session_opened(session) {
                self.session_id = None;
                self.replaying = false;
                self.transcript.take_items();
                fail(out, message);
                return;
            }
        }
        out.conversation = self.session_id.clone().filter(|_| resumed);
        if let (Some(hooks), Some(wake), Some(session)) =
            (&mut self.hooks, &self.wake, &self.session_id)
        {
            hooks.watch(session, wake.clone());
        }
        if std::mem::take(&mut self.replaying) {
            self.transcript.close();
            let summaries = match (&self.hooks, &self.session_id) {
                (Some(hooks), Some(session)) => hooks.summaries(session),
                _ => HashSet::new(),
            };
            out.event(ChatEvent::Items {
                items: compactions(self.transcript.take_items(), &summaries),
            });
        }
        self.config.adopt(result);
        self.publish(out);
        self.apply_selection(out);
    }

    fn failed_session(&mut self, message: String, out: &mut ProviderOutput) {
        let resumed = self.session_id.take().is_some();
        self.replaying = false;
        self.transcript.take_items();
        if resumed && !self.pinned {
            let params = self.session_params(None);
            self.call(out, Call::OpenSession, "session/new", params);
            return;
        }
        let explained = !resumed || out.blocked.is_some();
        fail(
            out,
            if explained {
                message
            } else {
                resume_failure(&message)
            },
        );
    }

    /// Applies the model and effort the session starts with, each once the agent adopted the
    /// previous one. When none is left the session takes messages, and a new conversation counts.
    fn apply_selection(&mut self, out: &mut ProviderOutput) {
        while let Some(next) = self.selection.take_next() {
            let current = match next.kind {
                StartKind::Model => &self.controls.model,
                StartKind::Effort => &self.controls.effort,
            };
            if current.as_ref() == Some(&next.value) {
                continue;
            }
            let session = self.session_id.as_deref().unwrap_or_default();
            match self.config.change(session, &next.setting()) {
                Ok(change) => {
                    self.call(out, Call::StartWith(next), change.method, change.params);
                    return;
                }
                Err(reason) if next.required => {
                    fail(out, next.refusal(&reason));
                    return;
                }
                Err(_) => {}
            }
        }
        out.conversation = self.session_id.clone();
        if !self.busy {
            out.status(ChatStatus::Idle);
        }
    }

    fn refuse_selection(&mut self, refused: StartSetting, error: &str, out: &mut ProviderOutput) {
        if refused.required {
            fail(out, refused.refusal(error));
            return;
        }
        let item = self.error_item(error);
        out.upsert(item);
        self.selection.keep_required();
        self.apply_selection(out);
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
        if self.compact_command().is_some() {
            commands.push(CommandOption::new(
                "compact",
                "Summarize the conversation to free up context",
                CommandAction::Compact,
            ));
        }
        commands.extend(self.agent_commands.iter().cloned());
        self.controls.commands = commands;
        out.controls(&self.controls);
    }

    fn begin_turn(&mut self, message: Queued, after_steer: bool, out: &mut ProviderOutput) {
        let mut prompt = message.prompt(after_steer);
        if let Some(output) = self.output.as_ref().filter(|_| !message.compaction) {
            prompt.push(json!({ "type": "text", "text": output.instructions() }));
        }
        let params = json!({ "sessionId": self.session_id, "prompt": prompt });
        let turn = Turn {
            item: message.item.id.clone(),
            started: Instant::now(),
            compaction: message.compaction,
            corrections: message.corrections,
        };
        self.call(out, Call::Prompt(turn), "session/prompt", params);
        self.busy = true;
        self.transcript.clear();
        if message.compaction {
            self.set_compacting(true, out);
        } else {
            out.upsert(message.item);
        }
        out.starts_turn = true;
        out.status(ChatStatus::Busy);
    }

    /// The next message not held for editing starts the following turn; a steer still queued
    /// cuts that turn in turn.
    fn begin_next_turn(&mut self, interrupted: bool, out: &mut ProviderOutput) {
        self.interrupting = false;
        let Some(mut next) = self
            .queued
            .iter()
            .position(|queued| !queued.held)
            .and_then(|index| self.queued.remove(index))
        else {
            out.status(ChatStatus::Idle);
            return;
        };
        out.event(ChatEvent::Remove {
            id: next.item.id.clone(),
        });
        if !next.steered() {
            next.item.status = None;
        }
        self.begin_turn(next, interrupted, out);
        if self.queued.iter().any(Queued::steered) {
            self.request_interrupt(out);
        }
    }

    /// Cancels the running turn once; ACP has the client cancel the requests still pending.
    fn request_interrupt(&mut self, out: &mut ProviderOutput) {
        if !self.busy || self.interrupting {
            return;
        }
        self.interrupting = true;
        out.write(json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": self.session_id },
        }));
        self.cancel_asked(out);
    }

    fn cancel_asked(&mut self, out: &mut ProviderOutput) {
        for (id, asked) in std::mem::take(&mut self.asked) {
            let answer = asked.cancelled();
            self.answer(asked.from, answer, out);
            out.event(ChatEvent::Resolved { id });
        }
    }

    /// Runs the message after the steers already waiting, once the agent confirms it stopped.
    fn queue_steer(&mut self, mut message: Queued, out: &mut ProviderOutput) {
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
            .position(|queued| queued.item.id == item_id && !queued.steered())
            .ok_or_else(|| "That message is no longer queued".into())
    }

    fn take_queued(&mut self, item_id: &str) -> Result<Queued, String> {
        let index = self.queued_index(item_id)?;
        Ok(self.queued.remove(index).unwrap())
    }

    /// A request that arrives while the turn is being cancelled is cancelled at once, so the
    /// user cannot approve what runs after they stopped it.
    fn ask(
        &mut self,
        from: Asker,
        (request, ask): (PendingRequest, Ask),
        out: &mut ProviderOutput,
    ) {
        let asked = Asked { from, ask };
        if self.interrupting {
            let answer = asked.cancelled();
            self.answer(asked.from, answer, out);
            return;
        }
        let id = asked.from.key();
        self.asked.insert(id.clone(), asked);
        out.event(ChatEvent::Pending {
            request: PendingRequest { id, ..request },
        });
    }

    fn withdraw(&mut self, id: String, out: &mut ProviderOutput) {
        if self.asked.remove(&id).is_some() {
            out.event(ChatEvent::Resolved { id });
        }
    }

    fn answer(&mut self, from: Asker, answer: HookAnswer, out: &mut ProviderOutput) {
        match from {
            Asker::Agent(id) => out.write(permissions::agent_reply(id, answer)),
            Asker::Hook(id) => {
                if let Some(hooks) = &mut self.hooks {
                    hooks.answer(&id, answer);
                }
            }
        }
    }

    fn set_compacting(&mut self, compacting: bool, out: &mut ProviderOutput) {
        if self.compacting != compacting {
            self.compacting = compacting;
            out.event(ChatEvent::Compacting { compacting });
        }
    }

    fn end_turn(&mut self, turn: Turn, message: &Value, out: &mut ProviderOutput) {
        self.busy = false;
        self.cancel_asked(out);
        self.set_compacting(false, out);
        out.events.extend(self.transcript.close());
        let result = &message["result"];
        let error = self.error_text(&message["error"]);
        let stop = (error.as_deref(), result["stopReason"].as_str());
        let finished = matches!(stop, (None, None | Some("end_turn"))) && !turn.compaction;
        match stop {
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
            (None, _) if turn.compaction => {
                out.upsert(ChatItem::new(
                    format!("compaction-{}", turn.item),
                    ItemKind::Notice,
                    COMPACTED,
                ));
            }
            _ => {}
        }
        if !result.is_null() && !turn.compaction {
            self.bind_agent_id(&turn.item, result, out);
        }
        if finished {
            self.hold_reply(&turn, out);
        }
        let duration_ms = turn.started.elapsed().as_millis() as u64;
        out.upsert(ChatItem::turn_summary(Some(duration_ms), None).unwrap());
        out.completes_turn = true;
        self.begin_next_turn(out.interrupted, out);
    }

    /// A reply that matches the schema becomes the turn's final reply as plain JSON; one that
    /// does not is sent back to the agent, then fails the turn once the corrections run out.
    fn hold_reply(&mut self, turn: &Turn, out: &mut ProviderOutput) {
        let Some(output) = &self.output else {
            return;
        };
        let reply = self.transcript.last_reply();
        let reason = match output.check(reply) {
            Ok(value) => {
                let whole = reply.and_then(|reply| serde_json::from_str::<Value>(reply).ok());
                if whole.as_ref() != Some(&value) {
                    let id = format!("structured-{}", turn.item);
                    out.upsert(ChatItem::new(id, ItemKind::Assistant, value.to_string()));
                }
                return;
            }
            Err(reason) => reason,
        };
        let Some(text) = output.correction(turn.corrections, &reason) else {
            let item = self.error_item(format!(
                "The reply does not match the result schema: {reason}"
            ));
            out.upsert(item);
            return;
        };
        if let Ok(mut correction) = self.user_message(&text, &[]) {
            correction.corrections = turn.corrections + 1;
            self.queued.push_front(correction);
        }
    }

    /// A turn that stored no message, like a cancelled one, leaves the hook naming an earlier
    /// message, whose checkpoints must stay its own.
    fn bind_agent_id(&mut self, item: &str, result: &Value, out: &mut ProviderOutput) {
        let (Some(hooks), Some(session)) = (&self.hooks, &self.session_id) else {
            return;
        };
        let agent_id = hooks
            .prompt_message_id(result)
            .or_else(|| hooks.last_user_message_id(session));
        if let Some(agent_id) = agent_id.filter(|id| self.transcript.claim(id)) {
            self.agent_ids.insert(item.to_string(), agent_id.clone());
            out.agent_ids.push((item.to_string(), agent_id));
        }
    }

    /// The agent refused for lack of sign-in, and its adapter can sign it in.
    fn offers_sign_in(&self, error: &Value) -> bool {
        let hinted = self.hooks.as_ref().and_then(|hooks| hooks.sign_in_hint());
        hinted.is_some() && error["code"] == AUTH_REQUIRED
    }

    fn error_text(&self, error: &Value) -> Option<String> {
        let message = error["message"].as_str()?;
        let hinted = self
            .hooks
            .as_ref()
            .and_then(|hooks| hooks.sign_in_hint())
            .and_then(|hint| sign_in_error(error, hint));
        Some(hinted.unwrap_or_else(|| message.to_string()))
    }

    fn handle_response(&mut self, call: Call, message: &Value, out: &mut ProviderOutput) {
        if matches!(call, Call::OpenSession) && self.offers_sign_in(&message["error"]) {
            self.controls.sign_in = true;
            out.controls(&self.controls);
        }
        if matches!(
            call,
            Call::OpenSession | Call::StartWith(_) | Call::Prompt(_)
        ) {
            out.blocked = refusal(&message["error"]);
        }
        let error = self.error_text(&message["error"]);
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
            }
            (Call::StartWith(refused), Some(error)) => self.refuse_selection(refused, &error, out),
            (Call::StartWith(_), None) => {
                self.config.adopt(result);
                self.publish(out);
                self.apply_selection(out);
            }
        }
    }

    fn handle_update(&mut self, update: &Value, out: &mut ProviderOutput) {
        let events = match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") if self.replaying => self.transcript.user_chunk(update),
            Some("agent_message_chunk" | "agent_thought_chunk") if self.compacting => Vec::new(),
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
        if self.session_id.is_none() || self.replaying {
            return Err(NOT_READY.into());
        }
        if !images.is_empty() && !self.capabilities.images {
            return Err("This agent does not accept images".into());
        }
        let saved = sent_images::store_all(images);
        let id = uuid::Uuid::new_v4().to_string();
        let item = ChatItem::new(
            id,
            ItemKind::User,
            user_display_text(text, images.len() - saved.len()),
        )
        .with_images(&saved);
        Ok(Queued {
            item,
            text: text.to_string(),
            images: images.to_vec(),
            context: std::mem::take(&mut self.context),
            held: false,
            compaction: false,
            corrections: 0,
        })
    }

    fn compact_command(&self) -> Option<&'static str> {
        self.hooks.as_ref()?.compact_command()
    }

    fn is_compaction(&self, text: &str) -> bool {
        self.compact_command() == Some(text.trim())
    }

    fn enqueue(&mut self, message: Queued, out: &mut ProviderOutput) {
        if self.busy {
            out.upsert(message.item.clone().with_status(QUEUED));
            self.queued.push_back(message);
        } else {
            self.begin_turn(message, false, out);
        }
    }
}

impl ChatProvider for AcpProvider {
    fn restore_selection(&mut self, selection: ModelSelection) {
        self.selection.restore(selection);
    }

    fn require_selection(&mut self, selection: ModelSelection) {
        self.selection.require(selection);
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
            (_, Some("session/request_permission")) if !message["id"].is_null() => {
                let asker = Asker::Agent(message["id"].clone());
                let lasting = self.lasting_approvals;
                self.ask(asker, permissions::permission(&message["params"], lasting), out);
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
            (_, Some(_)) => self.read_own_notification(&message["params"]),
            _ => {}
        }
    }

    fn send(
        &mut self,
        text: &str,
        images: &[ChatImage],
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        if images.is_empty() && self.is_compaction(text) {
            return self.compact(None, out);
        }
        let message = self.user_message(text, images)?;
        self.enqueue(message, out);
        Ok(())
    }

    /// ACP cannot add to a running turn: it is cancelled and the message runs once the agent
    /// confirms the turn ended.
    fn steer(&mut self, text: &str, out: &mut ProviderOutput) -> Result<(), String> {
        if self.is_compaction(text) {
            return self.compact(None, out);
        }
        let message = self.user_message(text, &[])?;
        if self.busy {
            self.queue_steer(message, out);
        } else {
            self.begin_turn(message, false, out);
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
        let compaction = edit.text.as_deref().map(|text| self.is_compaction(text));
        let message = &mut self.queued[index];
        message.held = false;
        if let Some(text) = &edit.text {
            message.compaction = compaction == Some(true);
            message.text = text.clone();
            let unsaved = message.images.len() - message.item.images.len();
            message.item.text = user_display_text(text, unsaved);
            out.upsert(message.item.clone().with_status(QUEUED));
        }
        if !self.busy {
            self.begin_next_turn(false, out);
        } else if edit.steer {
            self.steer_queued(item_id, out)?;
        }
        Ok(())
    }

    fn interrupt(&mut self, out: &mut ProviderOutput) {
        self.request_interrupt(out);
    }

    fn poll(&mut self, out: &mut ProviderOutput) {
        let requests = match &mut self.hooks {
            Some(hooks) => hooks.requests(),
            None => Vec::new(),
        };
        for request in requests {
            let (id, asked) = match request {
                HookRequest::Permission { id, request } => (
                    id,
                    permissions::permission(&request, self.lasting_approvals),
                ),
                HookRequest::Question { id, questions } => (id, permissions::question(questions)),
                HookRequest::Withdrawn { id } => {
                    self.withdraw(Asker::Hook(id).key(), out);
                    continue;
                }
            };
            self.ask(Asker::Hook(id), asked, out);
        }
    }

    fn side_channel(&mut self) -> Option<Receiver<()>> {
        self.signals.take()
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

    fn configuring(&self) -> bool {
        self.calls
            .values()
            .any(|call| matches!(call, Call::Configure(_)))
    }

    fn works_between_turns(&self, _now: std::time::SystemTime) -> bool {
        self.hooks
            .as_ref()
            .is_some_and(|hooks| hooks.works_between_turns())
    }

    /// The agent's compact command runs as a turn of its own; the summary it streams only shows
    /// as a compaction notice.
    fn compact(
        &mut self,
        instructions: Option<&str>,
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        let command = self
            .compact_command()
            .ok_or("This agent cannot compact the conversation")?;
        if instructions.is_some_and(|text| !text.trim().is_empty()) {
            return Err("This agent compacts without custom instructions".into());
        }
        let mut message = self.user_message(command, &[])?;
        self.context = std::mem::take(&mut message.context);
        message.compaction = true;
        self.enqueue(message, out);
        Ok(())
    }

    fn rename(&mut self, title: &str, _: &mut ProviderOutput) -> Result<(), String> {
        let session = self.session_id.as_deref().ok_or(NOT_READY)?;
        match &self.hooks {
            Some(hooks) => hooks.rename(session, title),
            None => Err("This agent cannot rename a running conversation".into()),
        }
    }

    fn agent_message_id(&self, item_id: &str) -> Option<String> {
        self.agent_ids.get(item_id).cloned()
    }

    fn refresh_usage(&mut self, out: &mut ProviderOutput) -> Result<(), String> {
        self.controls.usage = Some(PlanUsage::default());
        out.controls(&self.controls);
        Ok(())
    }

    fn respond(
        &mut self,
        request_id: &str,
        response: &ChatResponse,
        _: &ChatSnapshot,
        out: &mut ProviderOutput,
    ) -> Result<(), String> {
        let asked = self
            .asked
            .remove(request_id)
            .ok_or("That request is no longer pending")?;
        let answer = asked.answer(response);
        self.answer(asked.from, answer, out);
        out.event(ChatEvent::Resolved {
            id: request_id.to_string(),
        });
        Ok(())
    }

    /// Fails closed: an agent without an equivalent option gets a rejection.
    fn unattended_response(&self, default: PendingDefault) -> ChatResponse {
        let decision = match default {
            PendingDefault::Allow => permissions::ALLOW,
            PendingDefault::Deny => permissions::DENY,
        };
        ChatResponse {
            decision: Some(decision.into()),
            ..Default::default()
        }
    }
}

/// `error` followed by `hint` when the agent refused for lack of sign-in.
pub fn sign_in_error(error: &Value, hint: &str) -> Option<String> {
    let message = error["message"].as_str()?;
    (error["code"] == AUTH_REQUIRED).then(|| format!("{message}. {hint}"))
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

/// Why the agent's provider refused to work. ACP only has a code for a missing sign-in, so the
/// other refusals are told by what the error says.
fn refusal(error: &Value) -> Option<BlockKind> {
    if error["code"] == AUTH_REQUIRED {
        return Some(BlockKind::SignedOut);
    }
    let said = format!("{} {}", error["message"], error["data"]).to_lowercase();
    let says = |phrases: &[&str]| phrases.iter().any(|phrase| said.contains(phrase));
    if says(&USAGE_LIMITS) {
        Some(BlockKind::UsageLimit)
    } else if says(&SIGNED_OUT) {
        Some(BlockKind::SignedOut)
    } else {
        None
    }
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

/// A replayed summary shows as the compaction it stands for, without its reasoning, as a live
/// one does.
pub fn compactions(items: Vec<ChatItem>, summaries: &HashSet<String>) -> Vec<ChatItem> {
    items
        .into_iter()
        .filter_map(|item| match summaries.contains(&item.id) {
            false => Some(item),
            true if item.kind == ItemKind::Reasoning => None,
            true => Some(ChatItem::new(
                format!("compaction-{}", item.id),
                ItemKind::Notice,
                COMPACTED,
            )),
        })
        .collect()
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
