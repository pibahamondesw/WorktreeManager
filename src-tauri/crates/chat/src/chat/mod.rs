//! Embedded chat sessions keyed by session id, driving the installed agent CLI over stdio. Each
//! task agent has at most one primary (user) session; automation sessions run beside it.
//! Like terminals, a session outlives its pane: switching tasks detaches the webview sink, and
//! attaching again returns a snapshot plus live events from the same generation. Separate from
//! `terminal` on purpose — this layer speaks structured events, not a byte stream.

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod acp;
mod automation_tabs;
pub mod changes;
mod checkpoint_git;
mod checkpoints;
pub(crate) mod claude;
pub(crate) mod codex;
mod codex_elicitation;
mod codex_hooks;
#[cfg(test)]
mod elicitation_tests;

pub use pastes::purge_stale_chat_pastes;
#[cfg(test)]
mod conformance_tests;
mod containment;
#[cfg(test)]
mod containment_tests;
mod conversations;
mod detail;
mod file_preview;
mod files;
pub mod hand_over;
mod handoff;
mod headless;
pub mod history;
#[cfg(test)]
mod history_tests;
mod idle;
mod idle_compaction;
mod images;
pub mod interrupted;
mod live;
mod markdown;
mod mcp;
mod model;
pub mod pastes;
mod preferences;
mod questions;
mod reasoning;
pub mod resume;
mod scheduled_wakes;
pub mod sent_images;
mod sessions;
pub mod shell;
#[cfg(test)]
mod snapshot_budget_tests;
mod subagents;
pub mod tabs;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
mod turns;
mod window;

pub use automation_tabs::ItemTab;
pub use codex::set_app_version;
pub(crate) use conversations::ConversationFork;
pub use headless::HeadlessRequest;
pub use interrupted::record_interrupted_sessions;
pub(crate) use model::{
    resume_failure, ChatItem, ItemKind, PlanUsage, Question, QuestionOption, UsageWindow,
};
pub use preferences::ModelSelection;
pub(crate) use sessions::{exchange, truncate, SessionList, SessionSummary, LIST_LIMIT};

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

use super::agents::alerts;
use super::agents::permission::{PendingResolution, PermissionPolicy};
use super::agents::{AgentAdapter, Agents, ChatRequest};
use containment::{completes, locked, message_type};
use conversations::{Conversation, ConversationStore};
use detail::DetailView;
use handoff::{Handoff, HandoffLink, HandoffStore};
use live::{LiveBatch, LiveSink};
use model::{
    ChatEvent, ChatImage, ChatProvider, ChatResponse, ChatSetting, ChatSnapshot, ChatStatus,
    PendingRequest, ProviderOutput, QueuedEdit, ReviewTarget, UnansweredRequest,
};
use wtm_base::platform::plain_path;
use wtm_base::process::OwnedProcess;

pub const STATUS_EVENT: &str = "chat-status";
const EXIT_WAIT: Duration = Duration::from_secs(5);
const STDERR_TAIL: usize = 4096;
/// A process that left a child holding its stderr never reaches EOF; past this wait its failure is
/// reported with the stderr read so far.
const STDERR_DRAIN_WAIT: Duration = Duration::from_secs(2);
const SETTING_WAIT: Duration = Duration::from_secs(10);
const SETTING_POLL: Duration = Duration::from_millis(20);
const PENDING_CHECK_MIN: Duration = Duration::from_millis(10);
const PENDING_CHECK_MAX: Duration = Duration::from_secs(1);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatInfo {
    session_id: String,
    #[serde(flatten)]
    owner: ChatOwner,
    #[serde(flatten)]
    activity: ChatActivity,
}

/// Who started a session. The user's session of a task agent is its primary one, the one the
/// pane attaches to; automation sessions run beside it without taking its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatOrigin {
    User,
    Automation,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatOwner {
    task_id: String,
    agent: String,
    /// The chat tab a user session runs in, none for the main tab. An automation session keeps
    /// its conversation in this tab, `main` included, or apart from the tabs when it has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    tab: Option<String>,
    origin: ChatOrigin,
}

impl ChatOwner {
    fn user(task_id: &str, agent: &str, tab: Option<&str>) -> Self {
        Self {
            task_id: task_id.to_string(),
            agent: agent.to_string(),
            tab: tabs::extra_tab(tab).map(String::from),
            origin: ChatOrigin::User,
        }
    }

    fn is_side(&self) -> bool {
        tabs::is_side_tab(self.tab.as_deref())
    }

    /// The user session of `slot` (see [`tabs::slot`]) in the task.
    fn is_primary_of(&self, task_id: &str, slot: &str) -> bool {
        self.origin == ChatOrigin::User
            && self.task_id == task_id
            && tabs::slot(&self.agent, self.tab.as_deref()) == slot
    }

    /// Where the session's conversation is remembered: a user session keeps its tab's slot, the
    /// main tab's being the legacy `task:agent` key; other sessions get their own so they never
    /// replace what a tab resumes.
    fn conversation_slot(&self, session_id: &str) -> String {
        match (self.origin, &self.tab) {
            (ChatOrigin::Automation, None) => format!("{}#{session_id}", self.agent),
            (_, tab) => tabs::slot(&self.agent, tab.as_deref()),
        }
    }

    /// An automation session keeping its conversation in `slot` of the task.
    fn drives(&self, task_id: &str, slot: &str) -> bool {
        self.origin == ChatOrigin::Automation
            && self.task_id == task_id
            && self.tab.is_some()
            && tabs::slot(&self.agent, self.tab.as_deref()) == slot
    }
}

/// What the app's agent alerts follow; a change is broadcast as `chat-status`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatActivity {
    status: ChatStatus,
    /// An approval or question is pending an answer.
    waiting: bool,
    /// One of the pending requests is an approval.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    approval: bool,
    /// Background subagents keep the agent working after its turn ends.
    background_agents: bool,
    /// Other background work, such as commands, still runs after the turn ends.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    background_work: bool,
    /// When the usage limit that ended the turn renews, in unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    limit_resets_at: Option<i64>,
    /// The current turn reported an agent error.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    has_error: bool,
    /// The turn running, or the last one, is an idle compaction the app started, not the user.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    idle_compaction: bool,
}

struct Shared {
    provider: Box<dyn ChatProvider>,
    snapshot: ChatSnapshot,
    stdin: Option<ChildStdin>,
    sink: LiveSink,
    turns: turns::TurnTracker,
    reasoning: reasoning::ReasoningTracker,
    history_reply: Option<std::sync::mpsc::Sender<Result<(), String>>>,
    history_busy: bool,
    /// The conversation from another agent that this one continues.
    handoff: Option<Handoff>,
    /// Whether its conversation is kept as one that holds messages, once the agent reported it.
    written: Option<bool>,
    /// How an unattended session resolves requests no one answers.
    pending_resolution: Option<PendingResolution>,
    pending_deadlines: HashMap<String, Instant>,
    questions: Option<questions::QuestionLog>,
    /// When the last turn ended, by wall clock so a sleeping Mac still counts toward cache expiry.
    idle_since: Option<SystemTime>,
    idle_compacting: bool,
    /// When someone last used the chat, by wall clock so a sleeping Mac still counts.
    last_used: SystemTime,
    /// Set while a suspended chat's agent starts again.
    resuming: Option<idle::Resuming>,
    /// Commands the user ran that the agent reads with their next message.
    shell_context: Vec<String>,
    /// The user's commands still running, by row id.
    shells: HashMap<String, OwnedProcess>,
}

type Notify = Arc<dyn Fn(ChatActivity) + Send + Sync>;
type Remember = Arc<dyn Fn(KeptConversation) + Send + Sync>;

/// The conversation a session is on, for its task to resume.
struct KeptConversation {
    id: String,
    written: bool,
}

/// Someone wrote in the conversation itself, beyond what it carries from another agent.
fn has_messages(items: &[model::ChatItem]) -> bool {
    let mut own = items.iter().filter(|item| item.origin.is_none());
    own.any(|item| item.kind == ItemKind::User)
}

/// The agent resumed a conversation and its history shows that nobody wrote in it.
fn replays_no_message(events: &[ChatEvent]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, ChatEvent::Items { items } if !has_messages(items)))
}

const QUESTION_ANCHORS: usize = 16;

fn question_anchors(before: &[model::ChatItem]) -> Vec<String> {
    before
        .iter()
        .rev()
        .take_while(|item| item.origin.is_none())
        .filter(|item| item.status.as_deref() != Some(model::QUEUED))
        .take(QUESTION_ANCHORS)
        .map(|item| item.id.clone())
        .collect()
}

impl Shared {
    fn new(
        provider: Box<dyn ChatProvider>,
        snapshot: ChatSnapshot,
        turns: turns::TurnTracker,
    ) -> Self {
        Self {
            provider,
            snapshot,
            stdin: None,
            sink: LiveSink::default(),
            turns,
            reasoning: reasoning::ReasoningTracker::default(),
            history_reply: None,
            history_busy: false,
            handoff: None,
            written: None,
            pending_resolution: None,
            pending_deadlines: HashMap::new(),
            questions: None,
            idle_since: None,
            idle_compacting: false,
            last_used: SystemTime::now(),
            resuming: None,
            shell_context: Vec::new(),
            shells: HashMap::new(),
        }
    }

    fn waiting(&self) -> bool {
        !self.snapshot.pending.is_empty()
    }

    fn awaiting_approval(&self) -> bool {
        self.snapshot
            .pending
            .iter()
            .any(|request| matches!(request.kind, model::PendingKind::Approval { .. }))
    }

    fn activity(&self) -> ChatActivity {
        ChatActivity {
            status: self.snapshot.status.clone(),
            waiting: self.waiting(),
            approval: self.awaiting_approval(),
            background_agents: self.snapshot.background_agents,
            background_work: self.snapshot.background_work,
            limit_resets_at: self.snapshot.limit_resets_at(),
            has_error: self.snapshot.has_error(),
            idle_compaction: self.idle_compacting,
        }
    }

    fn notify_change(&self, before: ChatActivity, notify: &Notify) {
        let after = self.activity();
        if before != after {
            notify(after);
        }
    }

    fn prepend_carried(&self, items: &mut Vec<model::ChatItem>) {
        if let Some(handoff) = &self.handoff {
            items.splice(0..0, handoff.carried.iter().cloned());
        }
    }

    fn restore_questions(&self, items: &mut Vec<model::ChatItem>, fork_source: Option<&str>) {
        if let (Some(log), Some(conversation)) = (&self.questions, self.turns.conversation()) {
            log.restore(conversation, fork_source, items);
        }
    }

    /// Keeps a question with the items before it, so a reopened conversation places it after the
    /// nearest one its history still has: the app adds items, like errors, that it doesn't.
    fn keep_question(&self, id: &str) {
        let items = &self.snapshot.items;
        let question = items.iter().position(|item| item.id == id);
        if let (Some(log), Some(conversation), Some(index)) =
            (&self.questions, self.turns.conversation(), question)
        {
            log.keep(
                conversation,
                question_anchors(&items[..index]),
                &items[index],
            );
        }
    }

    fn keep_as_written(&mut self, conversation: &dyn Fn(KeptConversation)) {
        if self.written == Some(true) {
            return;
        }
        if let Some(id) = self.turns.conversation().map(String::from) {
            self.written = Some(true);
            conversation(KeptConversation { id, written: true });
        }
    }

    fn commit(
        &mut self,
        mut out: ProviderOutput,
        conversation: &dyn Fn(KeptConversation),
        notify: &Notify,
    ) {
        if out.completes_turn || out.blocked.is_some() {
            self.snapshot.blocked = out.blocked;
        }
        if out.completes_turn {
            self.idle_since = Some(SystemTime::now());
            self.count_turn_as_use();
            self.snapshot.interrupted = out.interrupted;
            self.turns.complete_turn();
            let unfinished_reasoning = self
                .snapshot
                .items
                .iter()
                .filter(|item| {
                    item.kind == ItemKind::Reasoning
                        && item.status.as_deref() == Some("inProgress")
                        && item.parent.is_none()
                })
                .map(|item| ChatEvent::Upsert {
                    item: item.clone().with_status("completed"),
                });
            out.events.splice(0..0, unfinished_reasoning);
        }
        if out.starts_turn {
            let before = self.activity();
            self.idle_since = None;
            self.idle_compacting = out.idle_compaction;
            self.count_turn_as_use();
            self.snapshot.interrupted = false;
            self.snapshot.blocked = None;
            self.snapshot.status = ChatStatus::Busy;
            self.notify_change(before, notify);
            self.turns.start_turn();
            self.keep_as_written(conversation);
        }
        let mut write_failure = None;
        for line in out.writes {
            let written = self
                .stdin
                .as_mut()
                .map(|stdin| writeln!(stdin, "{line}").and_then(|_| stdin.flush()));
            if let Some(Err(error)) = written {
                log::warn!("chat stdin write failed: {error}");
                write_failure = Some(error.to_string());
                break;
            }
        }
        if let Some(error) = write_failure {
            let mut failure = ProviderOutput::default();
            self.provider
                .shutdown("transport write failed", &mut failure);
            out.events.extend(failure.events);
            out.events.push(ChatEvent::Status {
                status: ChatStatus::Failed {
                    message: format!("Could not send response to agent: {error}"),
                },
            });
        }
        for denial in std::mem::take(&mut out.denials) {
            let denied = &mut self.snapshot.denied;
            if !denied
                .iter()
                .any(|known| known.tool_use_id == denial.tool_use_id)
            {
                denied.push(denial);
            }
        }
        let fork_source = out.conversation.and_then(|id| {
            let previous = self.turns.change_conversation(id.clone());
            let resumed = previous.as_ref() == Some(&id);
            let known = self.written.filter(|_| resumed);
            let written = known.unwrap_or(resumed && !replays_no_message(&out.events));
            self.written = Some(written);
            conversation(KeptConversation { id, written });
            previous
        });
        for mut event in out.events {
            match &mut event {
                ChatEvent::Upsert { item } => self.turns.attach(item),
                ChatEvent::Items { items } => {
                    let snapshot = &self.snapshot;
                    let copied = self.turns.copy_fork(items, fork_source.as_deref(), |id| {
                        snapshot.item(id).and_then(|prior| prior.checkpoint.clone())
                    });
                    if let Err(error) = copied {
                        log::warn!("could not copy fork checkpoints: {error}");
                    }
                    self.restore_questions(items, fork_source.as_deref());
                    self.prepend_carried(items);
                }
                ChatEvent::Pending { request } => self.start_deadline(&request.id),
                _ => {}
            }
            for event in self.reasoning.track(event, &self.snapshot, Instant::now()) {
                let before = self.activity();
                self.snapshot.apply(&event);
                self.notify_change(before, notify);
                self.sink.push(event, &self.snapshot, Instant::now());
            }
        }
        for id in out.kept {
            self.keep_question(&id);
        }
        for (item_id, agent_id) in out.agent_ids {
            if let Err(error) = self.turns.alias(&item_id, &agent_id) {
                log::warn!("could not bind checkpoints to the agent's message id: {error}");
            }
        }
        if let Some(background_agents) = out.background_agents {
            let before = self.activity();
            self.snapshot.background_agents = background_agents;
            self.notify_change(before, notify);
        }
        if let Some(background_work) = out.background_work {
            let before = self.activity();
            self.snapshot.background_work = background_work;
            self.notify_change(before, notify);
        }
        if let Some(result) = out.history_result {
            if let Some(reply) = self.history_reply.take() {
                let _ = reply.send(result);
            }
        }
    }

    fn count_turn_as_use(&mut self) {
        if !self.idle_compacting {
            self.last_used = SystemTime::now();
        }
    }

    fn replace_sink(&mut self, sink: Option<Channel<LiveBatch>>) {
        self.last_used = SystemTime::now();
        self.sink.replace(sink, self.snapshot.generation);
    }

    fn start_deadline(&mut self, request_id: &str) {
        if let Some(resolution) = self.pending_resolution {
            self.pending_deadlines
                .entry(request_id.to_string())
                .or_insert_with(|| Instant::now() + resolution.timeout);
        }
    }

    /// Resolves every request still pending past its deadline with the unattended default and
    /// records it for the Inbox.
    fn resolve_unanswered(
        &mut self,
        now: Instant,
        conversation: &dyn Fn(KeptConversation),
        notify: &Notify,
    ) {
        let Some(resolution) = self.pending_resolution else {
            return;
        };
        let pending = &self.snapshot.pending;
        self.pending_deadlines
            .retain(|id, _| pending.iter().any(|request| &request.id == id));
        let expired: Vec<PendingRequest> = pending
            .iter()
            .filter(|request| {
                self.pending_deadlines
                    .get(&request.id)
                    .is_some_and(|deadline| *deadline <= now)
            })
            .cloned()
            .collect();
        for request in expired {
            self.pending_deadlines.remove(&request.id);
            let response = self.provider.unattended_response(resolution.default);
            let mut out = ProviderOutput::default();
            let responded = self
                .provider
                .respond(&request.id, &response, &self.snapshot, &mut out);
            if responded.is_ok() {
                self.snapshot.unanswered.push(UnansweredRequest {
                    request,
                    resolution: resolution.default,
                });
                self.commit(out, conversation, notify);
            }
        }
    }

    /// Compacts once per idle period, only while nothing runs or waits on the user.
    fn compact_if_idle(
        &mut self,
        now: SystemTime,
        conversation: &dyn Fn(KeptConversation),
        notify: &Notify,
    ) {
        let (Some(idle_since), Some(cache_ttl)) =
            (self.idle_since, self.provider.prompt_cache_ttl())
        else {
            return;
        };
        let idle_for = now.duration_since(idle_since).unwrap_or_default();
        let quiet = self.snapshot.status == ChatStatus::Idle
            && !self.waiting()
            && !self.snapshot.background_agents;
        if !quiet || !idle_compaction::due(idle_for, cache_ttl, self.snapshot.controls.context) {
            return;
        }
        self.idle_since = None;
        let mut out = ProviderOutput::default();
        out.keep(idle_compaction::notice());
        if self.provider.compact(None, &mut out).is_ok() {
            out.idle_compaction = true;
            self.commit(out, conversation, notify);
        }
    }
}

/// Checks the session's pending requests until it ends.
fn watch_unanswered(
    shared: &Mutex<Shared>,
    timeout: Duration,
    conversation: &dyn Fn(KeptConversation),
    notify: &Notify,
) {
    let interval = timeout.clamp(PENDING_CHECK_MIN, PENDING_CHECK_MAX);
    loop {
        thread::sleep(interval);
        let mut state = shared.lock().unwrap();
        if !state.snapshot.status.is_live() {
            return;
        }
        if !state.history_busy {
            state.resolve_unanswered(Instant::now(), conversation, notify);
        }
    }
}

/// Hands the provider what its agent raised outside stdio, until the session ends.
fn watch_side_channel(session: &ChatSession, signals: &std::sync::mpsc::Receiver<()>) {
    loop {
        let signaled = signals.recv_timeout(PENDING_CHECK_MAX).is_ok();
        let goes_on = session.receive(
            || "side channel".into(),
            |state, out| {
                if signaled {
                    state.provider.poll(out);
                }
            },
        );
        if !goes_on {
            return;
        }
    }
}

/// Sends each batch of streaming deltas once its window closes, until the session ends.
fn flush_live_batches(shared: &Mutex<Shared>, wake: &Condvar) {
    let mut state = shared.lock().unwrap();
    while state.snapshot.status.is_live() {
        let now = Instant::now();
        let wait = match state.sink.due() {
            Some(due) if due <= now => {
                let Shared { sink, snapshot, .. } = &mut *state;
                sink.flush_due(snapshot, now);
                continue;
            }
            Some(due) => due - now,
            None => live::IDLE_WAIT,
        };
        state = wake.wait_timeout(state, wait).unwrap().0;
    }
}

#[derive(Clone)]
pub struct ChatSession {
    agent: String,
    shared: Arc<Mutex<Shared>>,
    process: Arc<Mutex<Option<OwnedProcess>>>,
    remember: Remember,
    notify: Notify,
    /// The latest activity, readable while a slow action holds `shared`.
    published: Arc<Mutex<ChatActivity>>,
}

fn publishing(published: Arc<Mutex<ChatActivity>>, notify: Notify) -> Notify {
    Arc::new(move |activity: ChatActivity| {
        *published.lock().unwrap() = activity.clone();
        notify(activity);
    })
}

struct SessionSetup {
    agent: String,
    generation: u64,
    turns: turns::TurnTracker,
    remember: Remember,
    notify: Notify,
    pending_resolution: Option<PendingResolution>,
    questions: Option<questions::QuestionLog>,
    /// What to do with the session while it idles; `None` for unattended sessions.
    idle: Option<idle::IdlePolicy>,
}

/// Spawns a launch as the task's chat, with its history and the conversation it continues.
/// Shared by opening a chat and relaunching one on a fork.
fn start_session(
    owner: &ChatOwner,
    launch: Launch,
    handoff: Option<Handoff>,
    setup: SessionSetup,
) -> Result<ChatSession, String> {
    let Launch {
        mut command,
        provider,
        history,
    } = launch;
    command
        .env(alerts::TASK_ENV, &owner.task_id)
        .env(alerts::SURFACE_ENV, "chat");
    if owner.origin == ChatOrigin::User && !owner.is_side() {
        let tab = owner.tab.as_deref().unwrap_or(tabs::MAIN_TAB);
        command
            .env(alerts::CHAT_AGENT_ENV, &owner.agent)
            .env(alerts::CHAT_TAB_ENV, tab);
    } else {
        command
            .env_remove(alerts::CHAT_AGENT_ENV)
            .env_remove(alerts::CHAT_TAB_ENV);
    }
    let session = ChatSession::spawn(command, provider, setup)?;
    {
        let mut state = session.shared.lock().unwrap();
        let mut items = history;
        items.append(&mut state.snapshot.items);
        state.turns.restore_history(&mut items);
        state.handoff = handoff;
        state.prepend_carried(&mut items);
        state.snapshot.items = items;
    }
    Ok(session)
}

impl ChatSession {
    fn spawn(
        mut command: Command,
        provider: Box<dyn ChatProvider>,
        setup: SessionSetup,
    ) -> Result<Self, String> {
        let SessionSetup {
            agent,
            generation,
            turns,
            remember,
            notify,
            pending_resolution,
            questions,
            idle,
        } = setup;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut process = OwnedProcess::spawn(&mut command)?;
        let child = process.child_mut();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or("agent stdout unavailable")?;
        let stderr = child.stderr.take();

        let mut shared = Shared::new(provider, ChatSnapshot::new(generation), turns);
        shared.stdin = stdin;
        shared.pending_resolution = pending_resolution;
        shared.questions = questions;
        let published = Arc::new(Mutex::new(shared.activity()));
        let shared = Arc::new(Mutex::new(shared));
        let process = Arc::new(Mutex::new(Some(process)));
        let session = Self {
            agent,
            shared,
            process,
            remember,
            notify: publishing(published.clone(), notify),
            published,
        };
        session.with_provider(|provider, _, out| {
            if pending_resolution.is_some() {
                provider.set_headless();
            }
            provider.start(out);
            Ok(())
        })?;

        let (shared, wake) = (
            session.shared.clone(),
            session.shared.lock().unwrap().sink.wake.clone(),
        );
        thread::spawn(move || flush_live_batches(&shared, &wake));

        let tail = Arc::new(Mutex::new(String::new()));
        let (stderr_drained, stderr_read) = std::sync::mpsc::channel::<()>();
        if let Some(stderr) = stderr {
            let tail = tail.clone();
            thread::spawn(move || {
                let _drained = stderr_drained;
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let mut tail = tail.lock().unwrap();
                    tail.push_str(&line);
                    tail.push('\n');
                    if let Some((cut, _)) = tail
                        .char_indices()
                        .find(|(i, _)| tail.len() - i <= STDERR_TAIL)
                    {
                        tail.drain(..cut);
                    }
                }
            });
        }

        if let Some(resolution) = pending_resolution {
            let (shared, remember, notify) = (
                session.shared.clone(),
                session.remember.clone(),
                session.notify.clone(),
            );
            thread::spawn(move || {
                watch_unanswered(&shared, resolution.timeout, &*remember, &notify)
            });
        }

        let side_channel = session.shared.lock().unwrap().provider.side_channel();
        if let Some(signals) = side_channel {
            let session = session.clone();
            thread::spawn(move || watch_side_channel(&session, &signals));
        }

        if let Some(policy) = idle {
            let session = session.clone();
            thread::spawn(move || idle::watch(&session, &policy, idle_compaction::CHECK_INTERVAL));
        }

        let reader = session.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let goes_on = reader.receive(
                    || message_type(&line),
                    |state, out| state.provider.handle_line(&line, &state.snapshot, out),
                );
                if !goes_on {
                    break;
                }
            }
            let code = wait_for_exit(&reader.process);
            let _ = stderr_read.recv_timeout(STDERR_DRAIN_WAIT);
            let mut state = reader.shared.lock().unwrap();
            if !state.snapshot.status.is_live() {
                return;
            }
            let stderr = tail.lock().unwrap().trim().to_string();
            let status = match code {
                Some(0) => ChatStatus::Exited { code },
                None if stderr.is_empty() => ChatStatus::Exited { code },
                _ => ChatStatus::Failed {
                    message: if stderr.is_empty() {
                        format!("Agent exited with code {}", code.unwrap_or(-1))
                    } else {
                        stderr
                    },
                },
            };
            let reason = "transport disconnected";
            state.end(reason, status, &reader.remember, &reader.notify);
        });
        Ok(session)
    }

    fn with_provider<T>(
        &self,
        action: impl FnOnce(
            &mut dyn ChatProvider,
            &ChatSnapshot,
            &mut ProviderOutput,
        ) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut state = self.shared.lock().unwrap();
        if state.history_busy {
            return Err("A conversation action is in progress".into());
        }
        if !state.snapshot.status.is_live() {
            return Err("The chat session has ended; restart it".into());
        }
        let mut out = ProviderOutput::default();
        let Shared {
            provider, snapshot, ..
        } = &mut *state;
        let result = action(provider.as_mut(), snapshot, &mut out)?;
        state.commit(out, &*self.remember, &self.notify);
        Ok(result)
    }

    /// Waits for the agent to take or refuse the settings it was asked to change, so what the
    /// controls show is what it runs with.
    fn wait_configured(&self, deadline: Instant) -> Result<(), String> {
        loop {
            let settled = {
                let state = self.shared.lock().unwrap();
                !state.provider.configuring() || !state.snapshot.status.is_live()
            };
            if settled {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("The agent has not confirmed the change".into());
            }
            thread::sleep(SETTING_POLL);
        }
    }

    fn send(&self, text: &str, images: &[ChatImage]) -> Result<(), String> {
        let mut state = self.shared.lock().unwrap();
        if state.history_busy || !state.snapshot.status.is_live() {
            return Err("The chat is unavailable during a conversation action".into());
        }
        self.deliver(&mut state, text, images)
    }

    /// Redirects the turn in progress with `text`; `false` without one, since steering never
    /// starts a turn.
    fn steer(&self, text: &str) -> Result<bool, String> {
        let mut state = self.shared.lock().unwrap();
        if state.history_busy || state.snapshot.status != ChatStatus::Busy {
            return Ok(false);
        }
        state.hand_shell_context(text);
        let mut out = ProviderOutput::default();
        state.provider.steer(text, &mut out)?;
        state.commit(out, &*self.remember, &self.notify);
        Ok(true)
    }

    fn deliver(&self, state: &mut Shared, text: &str, images: &[ChatImage]) -> Result<(), String> {
        state.hand_shell_context(text);
        let mut out = ProviderOutput::default();
        state.provider.send(text, images, &mut out)?;
        state.commit(out, &*self.remember, &self.notify);
        Ok(())
    }

    fn interrupt(&self) -> Result<(), String> {
        self.with_provider(|provider, _, out| {
            provider.interrupt(out);
            Ok(())
        })
    }

    fn respond(
        &self,
        request_id: &str,
        response: &ChatResponse,
        generation: u64,
    ) -> Result<(), String> {
        self.with_provider(|provider, snapshot, out| {
            if snapshot.generation != generation {
                return Err("That request belongs to an earlier chat session".into());
            }
            provider.respond(request_id, response, snapshot, out)
        })
    }

    fn attach(&self, sink: Channel<LiveBatch>) -> ChatSnapshot {
        let mut state = self.shared.lock().unwrap();
        state.replace_sink(Some(sink));
        let Shared { sink, snapshot, .. } = &mut *state;
        sink.snapshot_for_pane(snapshot)
    }

    fn load_earlier(&self, generation: u64) {
        let mut state = self.shared.lock().unwrap();
        if state.snapshot.generation == generation {
            let Shared { sink, snapshot, .. } = &mut *state;
            sink.load_earlier(snapshot);
        }
    }

    fn expand(&self, generation: u64, item_id: &str, view: Option<DetailView>) {
        let mut state = self.shared.lock().unwrap();
        if state.snapshot.generation == generation {
            let Shared { sink, snapshot, .. } = &mut *state;
            sink.expand(item_id, view, snapshot);
        }
    }

    fn detach(&self, generation: u64) {
        let mut state = self.shared.lock().unwrap();
        if state.snapshot.generation == generation {
            state.replace_sink(None);
        }
    }

    fn status(&self) -> ChatStatus {
        self.activity().status
    }

    /// Never waits for an action in progress: while one holds the session, its last published
    /// activity stands.
    fn activity(&self) -> ChatActivity {
        let mut published = self.published.lock().unwrap();
        if let Ok(state) = self.shared.try_lock() {
            *published = state.activity();
        }
        published.clone()
    }

    fn publish(&self, state: &Shared) {
        *self.published.lock().unwrap() = state.activity();
    }

    fn conversation(&self) -> Option<String> {
        locked(&self.shared)
            .turns
            .conversation()
            .map(str::to_string)
    }

    /// Terminate and tell listeners it ended; the conversation mapping is kept for resuming.
    fn stop(&self) {
        self.terminate();
        (self.notify)(ChatActivity {
            status: ChatStatus::Exited { code: None },
            waiting: false,
            approval: false,
            background_agents: false,
            background_work: false,
            limit_resets_at: None,
            has_error: false,
            idle_compaction: false,
        });
    }

    /// Always stops the agent, even one whose session broke.
    fn terminate(&self) {
        let shells = {
            let mut state = locked(&self.shared);
            completes(|| {
                let mut out = ProviderOutput::default();
                state.provider.shutdown("session closed", &mut out);
                state.commit(out, &*self.remember, &self.notify);
            });
            state.replace_sink(None);
            state.stdin = None;
            let Shared {
                reasoning,
                snapshot,
                ..
            } = &mut *state;
            for event in reasoning.track(
                ChatEvent::Status {
                    status: ChatStatus::Exited { code: None },
                },
                snapshot,
                Instant::now(),
            ) {
                snapshot.apply(&event);
            }
            self.publish(&state);
            std::mem::take(&mut state.shells)
        };
        drop(shells);
        self.stop_agent();
        locked(&self.shared).turns.complete_turn();
    }
}

/// Poll rather than block in `wait` so `terminate` can always take the process lock.
fn wait_for_exit(process: &Mutex<Option<OwnedProcess>>) -> Option<i32> {
    let deadline = Instant::now() + EXIT_WAIT;
    loop {
        match process.lock().unwrap().as_mut().map(OwnedProcess::poll) {
            Some(Ok(Some(code))) => return code,
            Some(Ok(None)) if Instant::now() < deadline => {}
            _ => return None,
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// A task and one of its chat slots (see [`tabs::slot`]).
type SessionKey = (String, String);
type OpenLock = Arc<tokio::sync::Mutex<()>>;

struct RegisteredChat {
    owner: ChatOwner,
    session: ChatSession,
}

/// Live sessions by session id; the primary of a task's chat slot is its user session.
#[derive(Default)]
struct Sessions(HashMap<String, RegisteredChat>);

enum PrimaryClaim {
    Open {
        session_id: String,
        session: ChatSession,
    },
    Replace {
        session_id: String,
        stale: Option<ChatSession>,
    },
}

impl Sessions {
    fn primary(&self, task_id: &str, slot: &str) -> Option<(&String, &ChatSession)> {
        self.0
            .iter()
            .find(|(_, chat)| chat.owner.is_primary_of(task_id, slot))
            .map(|(id, chat)| (id, &chat.session))
    }

    fn get(&self, session_id: &str) -> Option<&ChatSession> {
        self.0.get(session_id).map(|chat| &chat.session)
    }

    /// A live automation session keeps its conversation in the slot.
    fn driven(&self, task_id: &str, slot: &str) -> bool {
        self.0
            .values()
            .any(|chat| chat.owner.drives(task_id, slot) && chat.session.status().is_live())
    }

    /// The session holding a conversation, whichever tab or automation item runs it.
    fn holder(&self, conversation_id: &str) -> Option<&ChatOwner> {
        self.sessions()
            .find(|(_, session)| {
                session.status().is_open()
                    && session.conversation().as_deref() == Some(conversation_id)
            })
            .map(|(owner, _)| owner)
    }

    fn entry_of(&self, session: &ChatSession) -> Option<(String, ChatOwner)> {
        self.0
            .iter()
            .find(|(_, chat)| Arc::ptr_eq(&chat.session.shared, &session.shared))
            .map(|(id, chat)| (id.clone(), chat.owner.clone()))
    }

    fn sessions(&self) -> impl Iterator<Item = (&ChatOwner, &ChatSession)> {
        self.0.values().map(|chat| (&chat.owner, &chat.session))
    }

    /// Registers a session; a user session replaces the primary of its task's slot.
    fn insert(
        &mut self,
        session_id: String,
        owner: ChatOwner,
        session: ChatSession,
    ) -> Option<ChatSession> {
        let replaced = match owner.origin {
            ChatOrigin::User => self.remove_primary(
                &owner.task_id,
                &tabs::slot(&owner.agent, owner.tab.as_deref()),
            ),
            ChatOrigin::Automation => None,
        };
        let same_id = self.0.insert(session_id, RegisteredChat { owner, session });
        replaced.or(same_id.map(|chat| chat.session))
    }

    /// Keeps the open primary to attach to when asked to; otherwise frees its slot and keeps its id.
    fn claim_primary(&mut self, task_id: &str, slot: &str, mode: OpenMode) -> PrimaryClaim {
        match self.primary(task_id, slot) {
            Some((id, session)) if mode == OpenMode::Attach && session.status().is_open() => {
                PrimaryClaim::Open {
                    session_id: id.clone(),
                    session: session.clone(),
                }
            }
            Some((id, _)) => {
                let session_id = id.clone();
                PrimaryClaim::Replace {
                    session_id,
                    stale: self.remove_primary(task_id, slot),
                }
            }
            None => PrimaryClaim::Replace {
                session_id: uuid::Uuid::new_v4().to_string(),
                stale: None,
            },
        }
    }

    /// A session of the task agent by id, whoever started it.
    fn of_task(
        &self,
        session_id: &str,
        task_id: &str,
        agent: &str,
    ) -> Result<ChatSession, &'static str> {
        self.0
            .get(session_id)
            .filter(|chat| chat.owner.task_id == task_id && chat.owner.agent == agent)
            .map(|chat| chat.session.clone())
            .ok_or("No chat session with this id for this task")
    }

    /// The session a pane is attached to: the given one, or the slot's primary.
    fn attached(&self, task_id: &str, slot: &str, session_id: Option<&str>) -> Option<ChatSession> {
        match session_id {
            Some(id) => self.get(id),
            None => self.primary(task_id, slot).map(|(_, session)| session),
        }
        .cloned()
    }

    fn remove_primary(&mut self, task_id: &str, slot: &str) -> Option<ChatSession> {
        let id = self.primary(task_id, slot)?.0.clone();
        self.0.remove(&id).map(|chat| chat.session)
    }

    fn remove_task(&mut self, task_id: &str) -> Vec<ChatSession> {
        let ids: Vec<_> = self
            .0
            .iter()
            .filter(|(_, chat)| chat.owner.task_id == task_id)
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| self.0.remove(&id).map(|chat| chat.session))
            .collect()
    }

    fn list(&self) -> Vec<ChatInfo> {
        self.0
            .iter()
            .map(|(id, chat)| ChatInfo {
                session_id: id.clone(),
                owner: chat.owner.clone(),
                activity: chat.session.activity(),
            })
            .collect()
    }
}

pub struct ChatRegistry {
    history_timeout: Duration,
    sessions: Mutex<Sessions>,
    generation: AtomicU64,
    opening: Mutex<HashMap<SessionKey, OpenLock>>,
}

impl Default for ChatRegistry {
    fn default() -> Self {
        Self {
            history_timeout: Duration::from_secs(30),
            sessions: Mutex::default(),
            generation: AtomicU64::default(),
            opening: Mutex::default(),
        }
    }
}

impl ChatRegistry {
    pub fn shutdown_all(&self) {
        let sessions = std::mem::take(&mut *locked(&self.sessions));
        for chat in sessions.0.into_values() {
            completes(|| chat.session.terminate());
        }
    }

    pub fn has_turn_in_progress(&self) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .sessions()
            .any(|(_, session)| session.status().turn_in_progress())
    }

    fn live_conversations(&self) -> Vec<interrupted::InterruptedSession> {
        let users: Vec<_> = locked(&self.sessions)
            .sessions()
            .filter(|(owner, _)| owner.origin == ChatOrigin::User && !owner.is_side())
            .map(|(owner, session)| (owner.clone(), session.clone()))
            .collect();
        users
            .into_iter()
            .filter(|(_, session)| session.status().is_open())
            .filter_map(|(owner, session)| {
                Some(interrupted::InterruptedSession {
                    task_id: owner.task_id.clone(),
                    agent: owner.agent.clone(),
                    tab: owner.tab.clone(),
                    conversation_id: session.conversation()?,
                })
            })
            .collect()
    }

    /// One open at a time per task slot: a session is registered only after it spawns, so a
    /// second open racing the first (e.g. a pane remounting) would otherwise spawn a duplicate
    /// and leave the pane bound to the one that gets replaced.
    fn open_lock(&self, key: &SessionKey) -> OpenLock {
        self.opening
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_default()
            .clone()
    }

    fn remove(&self, task_id: &str, slot: &str) -> Option<ChatSession> {
        self.sessions.lock().unwrap().remove_primary(task_id, slot)
    }

    fn remove_task(&self, task_id: &str) -> Vec<ChatSession> {
        self.sessions.lock().unwrap().remove_task(task_id)
    }

    /// Acts on the primary session of the task's slot.
    fn with_session<T>(
        &self,
        task_id: &str,
        slot: &str,
        action: impl FnOnce(&ChatSession) -> Result<T, String>,
    ) -> Result<T, String> {
        let session = self
            .primary_session(task_id, slot)
            .ok_or("No chat session for this task")?;
        action(&session)
    }

    fn primary_session(&self, task_id: &str, slot: &str) -> Option<ChatSession> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .primary(task_id, slot)
            .map(|(_, session)| session.clone())
    }
}

fn conversation_store<R: Runtime>(app: &AppHandle<R>) -> Result<ConversationStore, String> {
    app.path()
        .app_data_dir()
        .map(|dir| ConversationStore::new(&dir))
        .map_err(|e| format!("app data dir: {e}"))
}

fn handoff_store<R: Runtime>(app: &AppHandle<R>) -> Result<HandoffStore, String> {
    app.path()
        .app_data_dir()
        .map(|dir| HandoffStore::new(&dir))
        .map_err(|e| format!("app data dir: {e}"))
}

pub use checkpoints::canonical_location;

pub fn forget_checkpoints(app_data: &Path, folders: &[String]) -> Result<(), String> {
    checkpoints::Checkpoints::new(app_data).forget_folders(folders)
}

/// The folders each stored checkpoint covers.
pub fn checkpointed_folders(app_data: &Path) -> Result<Vec<Vec<String>>, String> {
    checkpoints::Checkpoints::new(app_data).folders()
}

pub fn forget_unused_contents(app_data: &Path) -> Result<(), String> {
    checkpoints::Checkpoints::new(app_data).forget_unused_contents()
}

pub fn forget_questions(app_data: &Path, task_id: &str) -> Result<(), String> {
    questions::QuestionLog::new(app_data).forget_task(task_id)
}

fn canonical(path: &str) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| PathBuf::from(path))
        .to_string_lossy()
        .to_string()
}

/// The session about to start: who owns it and the canonical folders it runs in, the first being
/// its working directory.
struct SessionTarget {
    session_id: String,
    owner: ChatOwner,
    folders: Vec<String>,
}

impl SessionTarget {
    fn new(session_id: String, owner: ChatOwner, folders: &[String]) -> Result<Self, String> {
        if folders.is_empty() {
            return Err("No folders for this task".into());
        }
        Ok(Self {
            session_id,
            owner,
            folders: folders.iter().map(|folder| canonical(folder)).collect(),
        })
    }

    fn cwd(&self) -> &str {
        &self.folders[0]
    }

    fn extra_dirs(&self) -> Vec<String> {
        peer_dirs(&self.folders)
    }
}

/// The task's other folders, as the agent that may work in them names their files.
fn peer_dirs(folders: &[String]) -> Vec<String> {
    folders[1..]
        .iter()
        .map(|folder| plain_path(folder))
        .collect()
}

/// How any session reports its activity and remembers its conversation, whoever starts it.
fn session_setup<R: Runtime>(
    app: &AppHandle<R>,
    registry: &ChatRegistry,
    target: &SessionTarget,
    pending_resolution: Option<PendingResolution>,
    handoff_link: Option<HandoffLink>,
    expected_conversation: Option<String>,
) -> Result<SessionSetup, String> {
    let app_data = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let checkpoints = checkpoints::Checkpoints::new(&app_data);
    Ok(SessionSetup {
        agent: target.owner.agent.clone(),
        generation: registry.generation.fetch_add(1, Ordering::SeqCst) + 1,
        turns: turns::TurnTracker::new(checkpoints, target.folders.clone(), expected_conversation),
        remember: remember_conversation(&app_data, target, handoff_link),
        notify: broadcast_activity(app, target),
        idle: (target.owner.origin == ChatOrigin::User && !target.owner.is_side())
            .then(|| idle::IdlePolicy::of(app)),
        pending_resolution,
        questions: Some(questions::QuestionLog::new(&app_data).for_task(&target.owner.task_id)),
    })
}

/// Keeps the conversation for its task to resume. A session outside any task, as an automation
/// step without one, and a side chat have nothing to resume them, so nothing is kept.
fn remember_conversation(
    app_data: &std::path::Path,
    target: &SessionTarget,
    handoff_link: Option<HandoffLink>,
) -> Remember {
    let (store, handoffs) = (
        ConversationStore::new(app_data),
        HandoffStore::new(app_data),
    );
    let (task_id, agent, cwd) = (
        target.owner.task_id.clone(),
        target.owner.agent.clone(),
        target.cwd().to_string(),
    );
    let slot = target.owner.conversation_slot(&target.session_id);
    if task_id.is_empty() || target.owner.is_side() {
        return Arc::new(|_| {});
    }
    Arc::new(move |kept| {
        let KeptConversation {
            id: conversation_id,
            written,
        } = kept;
        if let Some(link) = &handoff_link {
            handoffs.link(&task_id, &agent, &conversation_id, link);
        }
        let conversation = Conversation {
            conversation_id,
            cwd: cwd.clone(),
            fork: None,
            written,
        };
        if let Err(error) = store.remember(&task_id, &slot, conversation) {
            log::warn!("could not remember chat conversation: {error}");
        }
    })
}

fn broadcast_activity<R: Runtime>(app: &AppHandle<R>, target: &SessionTarget) -> Notify {
    let (app, session_id, owner) = (app.clone(), target.session_id.clone(), target.owner.clone());
    Arc::new(move |activity| {
        let _ = app.emit(
            STATUS_EVENT,
            ChatInfo {
                session_id: session_id.clone(),
                owner: owner.clone(),
                activity,
            },
        );
    })
}

pub struct Launch {
    pub command: Command,
    pub provider: Box<dyn ChatProvider>,
    pub history: Vec<model::ChatItem>,
}

fn restore_model_selection<R: Runtime>(
    app: &AppHandle<R>,
    agent: &str,
    provider: &mut dyn ChatProvider,
) {
    match preferences::load(app, agent) {
        Ok(Some(selection)) => provider.restore_selection(selection),
        Ok(None) => {}
        Err(error) => {
            let message = format!("could not load chat model selection: {error}");
            log::warn!("{message}");
        }
    }
}

fn prepare_launch<R: Runtime>(
    app: &AppHandle<R>,
    adapter: &dyn AgentAdapter,
    owner: &ChatOwner,
    mut request: ChatRequest,
    handoff_from: Option<String>,
) -> Result<(Launch, Option<Handoff>), String> {
    pastes::add_task_pastes_dir(app, &owner.task_id, &mut request.extra_dirs);
    if owner.origin != ChatOrigin::User {
        return Ok((adapter.chat_launch(request)?, None));
    }
    let task_id = &owner.task_id;
    let agent = &owner.agent;
    let cwd = &request.cwd;
    let app_data = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let store = ConversationStore::new(&app_data);
    let handoffs = HandoffStore::new(&app_data);
    let link = match handoff_from {
        Some(source) => Some(HandoffLink {
            conversation_id: store
                .get(task_id, &tabs::slot(&source, owner.tab.as_deref()), cwd)
                .ok_or("There is no conversation to continue")?,
            agent: source,
        }),
        None => request
            .resume
            .as_deref()
            .and_then(|id| handoffs.source(task_id, agent, id)),
    };
    let handoff = link.map(|link| {
        let pending_fork = store
            .entry(task_id, &tabs::slot(&link.agent, owner.tab.as_deref()), cwd)
            .filter(|entry| entry.conversation_id == link.conversation_id)
            .and_then(|entry| entry.fork);
        let questions = questions::QuestionLog::new(&app_data);
        let agents = Agents::of(app);
        let first = link.clone();
        handoff::resolve(&handoffs, task_id, agent, link, |source| {
            let fork = pending_fork.as_ref().filter(|_| *source == first);
            let mut items =
                agents
                    .get(&source.agent)?
                    .history(cwd, &source.conversation_id, fork)?;
            questions.restore(&source.conversation_id, None, &mut items);
            Ok(items)
        })
    });
    if let Some(handoff) = &handoff {
        request.handoff = Some(handoff.digest.clone());
    }
    let mut launch = adapter.chat_launch(request)?;
    restore_model_selection(app, agent, launch.provider.as_mut());
    Ok((launch, handoff))
}

/// Attach to the running session, restart it on the same conversation, or start a fresh one.
/// A fresh one may continue the current conversation of `handoff_from`, another agent. An open
/// naming a session attaches to it as it is, whatever its mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OpenMode {
    Attach,
    Restart,
    Fresh,
}

/// The snapshot a pane attaches with, and the session it belongs to.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedChat {
    session_id: String,
    #[serde(flatten)]
    snapshot: ChatSnapshot,
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn chat_open<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    folders: Vec<String>,
    mode: OpenMode,
    conversation: Option<String>,
    handoff_from: Option<String>,
    session_id: Option<String>,
    on_event: Channel<LiveBatch>,
    tab: Option<String>,
    aside_of: Option<String>,
) -> Result<OpenedChat, String> {
    if let Some(session_id) = session_id {
        let session = registry
            .sessions
            .lock()
            .unwrap()
            .of_task(&session_id, &task_id, &agent)?;
        return Ok(OpenedChat {
            snapshot: session.attach(on_event),
            session_id,
        });
    }
    let agents = Agents::of(&app);
    let adapter = agents.get(&agent)?;
    if handoff_from.as_deref() == Some(agent.as_str()) {
        return Err("A conversation already continues in its own agent".into());
    }
    let tab = tabs::extra_tab(tab.as_deref());
    let reopening_side = tabs::is_side_tab(tab) && aside_of.is_none();
    if reopening_side && mode != OpenMode::Attach {
        return Err(SIDE_CHAT_ENDED.into());
    }
    let aside = match aside_of {
        Some(source) => aside_context(&registry, &task_id, &agent, tab, mode, &source)?,
        None => None,
    };
    let slot = tabs::slot(&agent, tab);
    let key = (task_id.clone(), slot.clone());
    let open_lock = registry.open_lock(&key);
    let _opening = open_lock.lock().await;
    if registry.sessions.lock().unwrap().driven(&task_id, &slot) {
        return Err(AUTOMATION_DRIVES_TAB.into());
    }
    let claim = registry
        .sessions
        .lock()
        .unwrap()
        .claim_primary(&task_id, &slot, mode);
    let (session_id, stale) = match claim {
        PrimaryClaim::Open {
            session_id,
            session,
        } => {
            return Ok(OpenedChat {
                snapshot: session.attach(on_event),
                session_id,
            })
        }
        PrimaryClaim::Replace { stale, .. } if reopening_side => {
            if let Some(stale) = stale {
                tauri::async_runtime::spawn_blocking(move || stale.terminate());
            }
            return Err(SIDE_CHAT_ENDED.into());
        }
        PrimaryClaim::Replace { session_id, stale } => (session_id, stale),
    };
    let owner = ChatOwner::user(&task_id, &agent, tab);
    let permission = PermissionPolicy::Interactive;
    let pending_resolution = permission.pending_resolution();
    if let Some(stale) = stale {
        tauri::async_runtime::spawn_blocking(move || stale.terminate())
            .await
            .map_err(|e| format!("Task failed: {e}"))?;
    }

    let target = SessionTarget::new(session_id, owner, &folders)?;
    let cwd = target.cwd().to_string();
    let extra_dirs = target.extra_dirs();
    let store = conversation_store(&app)?;
    let picked = conversation.is_some();
    let remembered = store.entry(&task_id, &slot, &cwd);
    let resume = match mode {
        OpenMode::Fresh => None,
        _ => conversation.or_else(|| Some(remembered.as_ref()?.conversation_id.clone())),
    };
    let resumed = remembered.filter(|entry| Some(&entry.conversation_id) == resume.as_ref());
    let written = resumed.as_ref().is_some_and(|entry| entry.written);
    let pinned = resume.is_some() && (picked || written);
    let fork = resumed.and_then(|entry| entry.fork);
    let expected_conversation = resume.clone();

    let (launch, handoff) = {
        let (app, owner) = (app.clone(), target.owner.clone());
        tauri::async_runtime::spawn_blocking(move || {
            let request = ChatRequest {
                cwd,
                extra_dirs,
                resume,
                pinned,
                fork,
                handoff: aside,
                permission,
                output_schema: None,
                name: None,
            };
            prepare_launch(&app, adapter.as_ref(), &owner, request, handoff_from)
        })
        .await
        .map_err(|e| format!("Task failed: {e}"))??
    };
    let setup = session_setup(
        &app,
        &registry,
        &target,
        pending_resolution,
        handoff.as_ref().map(|handoff| handoff.link.clone()),
        expected_conversation,
    );
    let session = start_session(&target.owner, launch, handoff, setup?)?;
    let snapshot = session.attach(on_event);
    let SessionTarget {
        session_id, owner, ..
    } = target;
    let previous = registry
        .sessions
        .lock()
        .unwrap()
        .insert(session_id.clone(), owner, session);
    if let Some(previous) = previous {
        tauri::async_runtime::spawn_blocking(move || previous.terminate());
    }
    Ok(OpenedChat {
        session_id,
        snapshot,
    })
}

/// A side chat lives only as long as its session; it never resumes or starts over.
const SIDE_CHAT_ENDED: &str = "This side chat has ended. Ask again with /btw.";
const AUTOMATION_DRIVES_TAB: &str =
    "An automation is working in this conversation; take it over to continue it";

/// What a side chat opening fresh in `tab` knows of the conversation open in the `source` tab.
fn aside_context(
    registry: &ChatRegistry,
    task_id: &str,
    agent: &str,
    tab: Option<&str>,
    mode: OpenMode,
    source: &str,
) -> Result<Option<String>, String> {
    if !tabs::is_side_tab(tab) || mode != OpenMode::Fresh {
        return Err("A side chat opens fresh in a side tab".into());
    }
    registry
        .with_session(task_id, &tabs::slot(agent, Some(source)), |session| {
            let state = session.shared.lock().unwrap();
            Ok(handoff::aside_digest(agent, &state.snapshot.items))
        })
        .map_err(|_| "Open the conversation before asking aside".to_string())
}

/// Acts on the tab's primary session once its agent runs, waking it when it was suspended.
fn with_awake_session<R: Runtime, T>(
    app: &AppHandle<R>,
    task_id: &str,
    agent: &str,
    tab: Option<&str>,
    action: impl FnOnce(&ChatSession) -> Result<T, String>,
) -> Result<T, String> {
    let registry = app.state::<ChatRegistry>();
    let slot = tabs::slot(agent, tab);
    registry.wake(app, task_id, &slot)?;
    registry.with_session(task_id, &slot, action)
}

#[tauri::command]
pub async fn chat_send<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    agent: String,
    text: String,
    images: Option<Vec<ChatImage>>,
    tab: Option<String>,
) -> Result<(), String> {
    let images = images.unwrap_or_default();
    blocking(move || {
        tabs::owner_writes(tabs::tab_store(&app), &task_id, tab.as_deref());
        with_awake_session(&app, &task_id, &agent, tab.as_deref(), |session| {
            session.send(&text, &images)
        })?;
        resume::cancel(&app, &task_id, &agent, tab.as_deref());
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn chat_configure<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    agent: String,
    setting: ChatSetting,
    tab: Option<String>,
) -> Result<(), String> {
    blocking(move || {
        let slot = tabs::slot(&agent, tab.as_deref());
        let session = app.state::<ChatRegistry>().primary_session(&task_id, &slot);
        if let (Some(session), ChatSetting::Mode(mode)) = (session, &setting) {
            session.resume_in_mode(mode);
        }
        let session = with_awake_session(&app, &task_id, &agent, tab.as_deref(), |session| {
            Ok(session.clone())
        })?;
        session.with_provider(|provider, _, out| provider.configure(&setting, out))?;
        if matches!(setting, ChatSetting::Model(_) | ChatSetting::Effort(_)) {
            session.wait_configured(Instant::now() + SETTING_WAIT)?;
            let state = session.shared.lock().unwrap();
            preferences::save(&app, &agent, &state.snapshot.controls)
                .map_err(|error| format!("Could not remember the model selection: {error}"))?;
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn chat_compact<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    agent: String,
    tab: Option<String>,
    instructions: Option<String>,
) -> Result<(), String> {
    blocking(move || {
        tabs::owner_writes(tabs::tab_store(&app), &task_id, tab.as_deref());
        with_awake_session(&app, &task_id, &agent, tab.as_deref(), |session| {
            session.with_provider(|provider, _, out| provider.compact(instructions.as_deref(), out))
        })
    })
    .await
}

#[tauri::command]
pub async fn chat_review<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    agent: String,
    target: ReviewTarget,
    tab: Option<String>,
) -> Result<(), String> {
    blocking(move || {
        tabs::owner_writes(tabs::tab_store(&app), &task_id, tab.as_deref());
        with_awake_session(&app, &task_id, &agent, tab.as_deref(), |session| {
            session.with_provider(|provider, _, out| provider.review(&target, out))
        })
    })
    .await
}

#[tauri::command]
pub async fn chat_refresh_usage<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    agent: String,
    tab: Option<String>,
) -> Result<(), String> {
    blocking(move || {
        with_awake_session(&app, &task_id, &agent, tab.as_deref(), |session| {
            session.with_provider(|provider, _, out| provider.refresh_usage(out))
        })
    })
    .await
}

#[tauri::command]
pub async fn chat_file_search(
    folders: Vec<String>,
    query: String,
) -> Result<Vec<files::FileMatch>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        files::search(&folders, &query, home.as_deref())
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))
}

#[tauri::command]
pub async fn chat_read_image(path: String) -> Result<images::DroppedImage, String> {
    blocking(move || images::read(std::path::Path::new(&path))).await
}

#[tauri::command]
pub async fn chat_clipboard_text() -> Result<String, String> {
    blocking(wtm_base::platform::clipboard_text).await
}

#[tauri::command]
pub async fn chat_read_markdown(
    folders: Vec<String>,
    base: Option<String>,
    path: String,
) -> Result<markdown::MarkdownDocument, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        markdown::read(&folders, base.as_deref(), &path, home.as_deref())
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn chat_read_file(
    folders: Vec<String>,
    base: Option<String>,
    path: String,
) -> Result<file_preview::PreviewFile, String> {
    blocking(move || {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        file_preview::read(&folders, base.as_deref(), &path, home.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn chat_write_file(
    path: String,
    original: String,
    text: String,
) -> Result<file_preview::PreviewFile, String> {
    blocking(move || file_preview::write(&path, &original, &text)).await
}

#[tauri::command(async)]
pub fn chat_interrupt(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    tab: Option<String>,
) -> Result<(), String> {
    registry.with_session(
        &task_id,
        &tabs::slot(&agent, tab.as_deref()),
        ChatSession::interrupt,
    )
}

/// Redirects the turn in progress with a message the user queued during it.
#[tauri::command(async)]
pub fn chat_steer_queued(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    item_id: String,
    tab: Option<String>,
) -> Result<(), String> {
    registry.with_session(&task_id, &tabs::slot(&agent, tab.as_deref()), |session| {
        session.with_provider(|provider, _, out| provider.steer_queued(&item_id, out))
    })
}

#[tauri::command(async)]
pub fn chat_unqueue(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    item_id: String,
    tab: Option<String>,
) -> Result<(), String> {
    registry.with_session(&task_id, &tabs::slot(&agent, tab.as_deref()), |session| {
        session.with_provider(|provider, _, out| provider.unqueue(&item_id, out))
    })
}

/// Holds a queued message while the user edits it and returns its text.
#[tauri::command(async)]
pub fn chat_hold_queued(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    item_id: String,
    tab: Option<String>,
) -> Result<String, String> {
    registry.with_session(&task_id, &tabs::slot(&agent, tab.as_deref()), |session| {
        session.with_provider(|provider, _, out| provider.hold_queued(&item_id, out))
    })
}

#[tauri::command(async)]
pub fn chat_release_queued(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    item_id: String,
    edit: QueuedEdit,
    tab: Option<String>,
) -> Result<(), String> {
    registry.with_session(&task_id, &tabs::slot(&agent, tab.as_deref()), |session| {
        session.with_provider(|provider, _, out| provider.release_queued(&item_id, &edit, out))
    })
}

#[tauri::command(async)]
pub fn chat_respond(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    request_id: String,
    response: ChatResponse,
    generation: u64,
    tab: Option<String>,
) -> Result<(), String> {
    registry.with_session(&task_id, &tabs::slot(&agent, tab.as_deref()), |session| {
        session.respond(&request_id, &response, generation)
    })
}

/// Sends an expanded row's output to the pane, or stops when `view` is `None`.
#[tauri::command(async)]
pub fn chat_expand_detail(
    registry: State<'_, ChatRegistry>,
    session_id: String,
    generation: u64,
    item_id: String,
    view: Option<DetailView>,
) {
    let session = registry.sessions.lock().unwrap().get(&session_id).cloned();
    if let Some(session) = session {
        session.expand(generation, &item_id, view);
    }
}

/// Sends the pane the page of history before the oldest item it holds.
#[tauri::command(async)]
pub fn chat_load_earlier(registry: State<'_, ChatRegistry>, session_id: String, generation: u64) {
    let session = registry.sessions.lock().unwrap().get(&session_id).cloned();
    if let Some(session) = session {
        session.load_earlier(generation);
    }
}

#[tauri::command(async)]
pub fn chat_detach(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    generation: u64,
    session_id: Option<String>,
    tab: Option<String>,
) {
    let slot = tabs::slot(&agent, tab.as_deref());
    let session =
        registry
            .sessions
            .lock()
            .unwrap()
            .attached(&task_id, &slot, session_id.as_deref());
    if let Some(session) = session {
        session.detach(generation);
    }
}

fn primary_folder(folders: &[String]) -> Result<String, String> {
    folders
        .first()
        .map(|folder| canonical(folder))
        .ok_or_else(|| "No folders for this task".to_string())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn chat_sessions<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    agent: String,
    folders: Vec<String>,
) -> Result<SessionList, String> {
    let adapter = Agents::of(&app).get(&agent)?;
    let cwd = primary_folder(&folders)?;
    let current = conversation_store(&app)?.get(&task_id, &agent, &cwd);
    blocking(move || adapter.sessions(&cwd, current.as_deref())).await
}

/// Signs `agent` in to its account from the task's main folder, for a chat it refused signed out,
/// sending `pages` each page where the user finishes signing in.
#[tauri::command]
pub async fn chat_sign_in<R: Runtime>(
    app: AppHandle<R>,
    agent: String,
    folders: Vec<String>,
    pages: Channel<String>,
) -> Result<(), String> {
    let adapter = Agents::of(&app).get(&agent)?;
    let cwd = primary_folder(&folders)?;
    blocking(move || {
        adapter.sign_in(&cwd, &|page| {
            let _ = pages.send(page.to_string());
        })
    })
    .await
}

/// A task's conversation as another task's agent reads it on demand, through `wtm task conversation`.
#[tauri::command]
pub async fn chat_conversation_digest<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    agent: String,
    folders: Vec<String>,
    conversation_id: String,
) -> Result<String, String> {
    let adapter = Agents::of(&app).get(&agent)?;
    let cwd = primary_folder(&folders)?;
    let app_data = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let fork = conversation_store(&app)?.fork_of(&task_id, &conversation_id, &cwd);
    blocking(move || {
        let mut items = adapter.history(&cwd, &conversation_id, fork.as_ref())?;
        questions::QuestionLog::new(&app_data).restore(&conversation_id, None, &mut items);
        handoff::reference_digest(&agent, &items)
            .ok_or_else(|| format!("Conversation {conversation_id} has no messages"))
    })
    .await
}

/// A live session owns its transcript, so it is renamed through its own process rather than by
/// resuming the same conversation concurrently.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn chat_session_rename<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    folders: Vec<String>,
    id: String,
    title: String,
    tab: Option<String>,
) -> Result<(), String> {
    let adapter = Agents::of(&app).get(&agent)?;
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("The name cannot be empty".into());
    }
    let held_by_automation = registry
        .sessions
        .lock()
        .unwrap()
        .holder(&id)
        .is_some_and(|owner| owner.origin == ChatOrigin::Automation);
    if held_by_automation {
        return Err(AUTOMATION_DRIVES_TAB.into());
    }
    let cwd = primary_folder(&folders)?;
    let slot = tabs::slot(&agent, tab.as_deref());
    let current = conversation_store(&app)?.get(&task_id, &slot, &cwd);
    if adapter.live_session_renames_itself() && current.as_deref() == Some(id.as_str()) {
        let live = registry
            .with_session(&task_id, &slot, |session| {
                if !session.status().is_live() {
                    return Err("not live".to_string());
                }
                session.with_provider(|provider, _, out| provider.rename(&title, out))
            })
            .is_ok();
        if live {
            tabs::announce(&app, &task_id);
            return Ok(());
        }
    }
    blocking(move || adapter.rename_session(&cwd, &id, &title)).await?;
    tabs::announce(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn chat_session_archive<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    folders: Vec<String>,
    id: String,
) -> Result<(), String> {
    let adapter = Agents::of(&app).get(&agent)?;
    let cwd = primary_folder(&folders)?;
    if conversation_store(&app)?
        .get(&task_id, &agent, &cwd)
        .as_deref()
        == Some(id.as_str())
    {
        return Err("The current conversation cannot be archived".into());
    }
    if registry.sessions.lock().unwrap().holder(&id).is_some() {
        return Err("An agent is working in this conversation; it cannot be archived".into());
    }
    blocking(move || adapter.archive_session(&cwd, &id)).await
}

/// Stop one tab's chat but keep its conversation mapping, for the chat/terminal switch and a
/// tab handing its chat to another agent.
#[tauri::command]
pub async fn chat_stop(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    tab: Option<String>,
) -> Result<(), String> {
    let Some(session) = registry.remove(&task_id, &tabs::slot(&agent, tab.as_deref())) else {
        return Ok(());
    };
    tauri::async_runtime::spawn_blocking(move || session.stop())
        .await
        .map_err(|e| format!("Task failed: {e}"))
}

#[tauri::command]
pub async fn chat_close<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, ChatRegistry>,
    task_id: String,
) -> Result<(), String> {
    let removed = registry.remove_task(&task_id);
    tauri::async_runtime::spawn_blocking(move || {
        for session in removed {
            session.terminate();
        }
        if let Ok(store) = conversation_store(&app) {
            if let Err(error) = store.forget_task(&task_id) {
                log::warn!("could not forget chat conversations: {error}");
            }
        }
        if let Ok(store) = handoff_store(&app) {
            store.forget_task(&task_id);
        }
        tabs::forget_task(tabs::tab_store(&app), &task_id);
        subagents::forget_task(subagents::subagent_store(&app), &task_id);
        interrupted::forget_task(&app, &task_id);
        resume::forget_task(&app, &task_id);
        pastes::forget_task(&app, &task_id);
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))
}

#[tauri::command(async)]
pub fn chat_list(registry: State<'_, ChatRegistry>) -> Vec<ChatInfo> {
    registry.sessions.lock().unwrap().list()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::model::{ChatItem, ItemKind};
    use super::test_support::{insert_live_session, set_turn};
    use super::*;
    use crate::agents::permission::PendingDefault;

    const SETTLE_DEADLINE: Duration = Duration::from_secs(60);

    #[derive(Default)]
    pub(super) struct Echo {
        pub(super) broken: bool,
    }

    impl Echo {
        fn work(&self) {
            assert!(!self.broken, "broken by a message");
        }
    }

    fn checkpoint_session(
        fixture: &checkpoints::tests::Fixture,
        provider: Box<dyn ChatProvider>,
    ) -> Shared {
        let mut snapshot = ChatSnapshot::new(1);
        snapshot.status = ChatStatus::Idle;
        Shared::new(
            provider,
            snapshot,
            fixture_turns(fixture, fixture.folders.clone()),
        )
    }

    fn fixture_turns(
        fixture: &checkpoints::tests::Fixture,
        folders: Vec<String>,
    ) -> turns::TurnTracker {
        turns::TurnTracker::new(
            checkpoints::Checkpoints::new(&fixture.dir.join("app-data")),
            folders,
            Some("conv".into()),
        )
    }

    fn send_checkpoint_message(shared: &mut Shared, text: &str) -> Option<String> {
        let mut out = ProviderOutput::default();
        shared.provider.send(text, &[], &mut out).unwrap();
        let item = out.events.iter().find_map(|event| match event {
            ChatEvent::Upsert { item } if item.kind == ItemKind::User => Some(item.id.clone()),
            _ => None,
        });
        let notify: Notify = Arc::new(|_| {});
        shared.commit(out, &drop, &notify);
        item
    }

    fn feed_checkpoint_line(shared: &mut Shared, line: serde_json::Value) {
        let mut out = ProviderOutput::default();
        shared
            .provider
            .handle_line(&line.to_string(), &shared.snapshot, &mut out);
        let notify: Notify = Arc::new(|_| {});
        shared.commit(out, &drop, &notify);
    }

    impl ChatProvider for Echo {
        fn require_selection(&mut self, _: ModelSelection) {}
        fn start(&mut self, out: &mut ProviderOutput) {
            out.conversation = Some("conv".into());
            out.status(ChatStatus::Idle);
        }
        fn shutdown(&mut self, _: &str, _: &mut ProviderOutput) {
            self.work();
        }
        fn poll(&mut self, _: &mut ProviderOutput) {
            self.work();
        }
        fn handle_line(&mut self, line: &str, _: &ChatSnapshot, out: &mut ProviderOutput) {
            self.work();
            out.upsert(ChatItem::new(line, ItemKind::Assistant, line));
        }
        fn send(
            &mut self,
            text: &str,
            _: &[ChatImage],
            out: &mut ProviderOutput,
        ) -> Result<(), String> {
            out.writes.push(text.to_string());
            Ok(())
        }
        fn interrupt(&mut self, _: &mut ProviderOutput) {}
        fn add_context(&mut self, _: String) {}
        fn configure(&mut self, _: &ChatSetting, _: &mut ProviderOutput) -> Result<(), String> {
            Ok(())
        }
        fn compact(
            &mut self,
            _instructions: Option<&str>,
            out: &mut ProviderOutput,
        ) -> Result<(), String> {
            out.upsert(ChatItem::new("compact", ItemKind::User, "/compact"));
            out.starts_turn = true;
            out.status(ChatStatus::Busy);
            Ok(())
        }
        fn works_between_turns(&self, _: SystemTime) -> bool {
            false
        }
        fn prompt_cache_ttl(&self) -> Option<Duration> {
            Some(Duration::from_secs(3600))
        }
        fn refresh_usage(&mut self, _: &mut ProviderOutput) -> Result<(), String> {
            Ok(())
        }
        fn respond(
            &mut self,
            _: &str,
            _: &ChatResponse,
            _: &ChatSnapshot,
            _: &mut ProviderOutput,
        ) -> Result<(), String> {
            Ok(())
        }
        fn unattended_response(&self, _: PendingDefault) -> ChatResponse {
            ChatResponse::default()
        }
    }

    fn wait_for(session: &ChatSession, done: impl Fn(&ChatSnapshot) -> bool) -> ChatSnapshot {
        let deadline = Instant::now() + SETTLE_DEADLINE;
        loop {
            let snapshot = session.shared.lock().unwrap().snapshot.clone();
            if done(&snapshot) || Instant::now() > deadline {
                return snapshot;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub(super) fn spawn(
        script: &str,
        remembered: Arc<Mutex<Vec<String>>>,
        statuses: Arc<Mutex<Vec<ChatStatus>>>,
    ) -> ChatSession {
        let mut provider = Echo::default();
        provider.require_selection(ModelSelection::default());
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let setup = SessionSetup {
            agent: "claude".into(),
            generation: 7,
            turns: Default::default(),
            remember: Arc::new(move |kept| remembered.lock().unwrap().push(kept.id)),
            notify: Arc::new(move |activity: ChatActivity| {
                statuses.lock().unwrap().push(activity.status)
            }),
            pending_resolution: None,
            questions: None,
            idle: None,
        };
        ChatSession::spawn(command, Box::new(provider), setup).unwrap()
    }

    #[test]
    fn agents_without_a_queue_refuse_queued_message_actions() {
        let mut out = ProviderOutput::default();
        assert!(Echo::default().steer_queued("x", &mut out).is_err());
        assert!(Echo::default().unqueue("x", &mut out).is_err());
        assert!(Echo::default().hold_queued("x", &mut out).is_err());
        let release = Echo::default().release_queued("x", &QueuedEdit::default(), &mut out);
        assert!(release.is_err());
        Echo::default().steer("now", &mut out).unwrap();
        assert_eq!(out.writes, ["now"]);
    }

    #[test]
    fn agents_without_a_side_channel_raise_nothing_outside_stdio() {
        let mut out = ProviderOutput::default();
        let mut provider = claude::ClaudeProvider::new("conv".into());
        assert!(provider.side_channel().is_none());
        provider.poll(&mut out);
        assert!(out.events.is_empty());
    }

    pub(super) fn idle_after_turn(context_tokens: u64) -> (Shared, SystemTime) {
        let mut shared = Shared::new(
            Box::new(Echo::default()),
            ChatSnapshot::new(1),
            Default::default(),
        );
        shared.snapshot.status = ChatStatus::Idle;
        shared.snapshot.controls.context = Some(model::ContextUsage {
            used: context_tokens,
            max: 1_000_000,
        });
        let notify: Notify = Arc::new(|_| {});
        let ended = ProviderOutput {
            completes_turn: true,
            ..Default::default()
        };
        shared.commit(ended, &drop, &notify);
        let idle_since = shared.idle_since.unwrap();
        (shared, idle_since)
    }

    fn compacted_kinds(shared: &mut Shared, at: SystemTime) -> Vec<ItemKind> {
        let notify: Notify = Arc::new(|_| {});
        shared.compact_if_idle(at, &drop, &notify);
        shared.snapshot.items.iter().map(|item| item.kind).collect()
    }

    #[test]
    fn an_idle_chat_with_a_large_context_compacts_once_before_its_cache_expires() {
        let (mut shared, idle_since) = idle_after_turn(250_000);
        let minutes = |m: u64| idle_since + Duration::from_secs(m * 60);
        assert!(compacted_kinds(&mut shared, minutes(50)).is_empty());
        assert_eq!(
            compacted_kinds(&mut shared, minutes(56)),
            [ItemKind::Notice, ItemKind::User]
        );
        assert_eq!(compacted_kinds(&mut shared, minutes(57)).len(), 2);
    }

    #[test]
    fn idle_compaction_turns_are_reported_as_started_by_the_app_until_the_user_starts_one() {
        let (mut shared, idle_since) = idle_after_turn(250_000);
        let reported = Arc::new(Mutex::new(Vec::new()));
        let notify: Notify = {
            let reported = reported.clone();
            Arc::new(move |activity: ChatActivity| {
                reported
                    .lock()
                    .unwrap()
                    .push((activity.status, activity.idle_compaction))
            })
        };
        shared.compact_if_idle(idle_since + Duration::from_secs(56 * 60), &drop, &notify);
        let mut ended = ProviderOutput {
            completes_turn: true,
            ..Default::default()
        };
        ended.status(ChatStatus::Idle);
        shared.commit(ended, &drop, &notify);
        let mut next = ProviderOutput {
            starts_turn: true,
            ..Default::default()
        };
        next.status(ChatStatus::Busy);
        shared.commit(next, &drop, &notify);
        assert_eq!(
            *reported.lock().unwrap(),
            [
                (ChatStatus::Busy, true),
                (ChatStatus::Idle, true),
                (ChatStatus::Busy, false)
            ]
        );
    }

    #[test]
    fn the_idle_watcher_compacts_while_enabled_and_stops_with_the_session() {
        let session = spawn("cat", Arc::default(), Arc::default());
        {
            let (mut idle, _) = idle_after_turn(250_000);
            idle.idle_since = Some(SystemTime::now() - Duration::from_secs(56 * 60));
            let mut state = session.shared.lock().unwrap();
            idle.stdin = state.stdin.take();
            *state = idle;
        }
        let enabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watcher = {
            let (session, enabled) = (session.clone(), enabled.clone());
            let policy = idle::IdlePolicy {
                compacts: Arc::new(move || enabled.load(Ordering::SeqCst)),
                suspends_after: Arc::new(|| None),
            };
            thread::spawn(move || idle::watch(&session, &policy, Duration::from_millis(5)))
        };
        let compacted = || !session.shared.lock().unwrap().snapshot.items.is_empty();
        thread::sleep(Duration::from_millis(50));
        assert!(!compacted());
        enabled.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + SETTLE_DEADLINE;
        while !compacted() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(compacted());
        session.terminate();
        watcher.join().unwrap();
    }

    #[test]
    fn idle_compaction_skips_small_busy_backgrounded_or_expired_chats() {
        let due = |idle_since: SystemTime| idle_since + Duration::from_secs(56 * 60);
        let (mut small, idle_since) = idle_after_turn(10_000);
        assert!(compacted_kinds(&mut small, due(idle_since)).is_empty());

        let (mut busy, idle_since) = idle_after_turn(250_000);
        busy.snapshot.status = ChatStatus::Busy;
        assert!(compacted_kinds(&mut busy, due(idle_since)).is_empty());

        let (mut backgrounded, idle_since) = idle_after_turn(250_000);
        backgrounded.snapshot.background_agents = true;
        assert!(compacted_kinds(&mut backgrounded, due(idle_since)).is_empty());

        let (mut expired, idle_since) = idle_after_turn(250_000);
        let after_expiry = idle_since + Duration::from_secs(61 * 60);
        assert!(compacted_kinds(&mut expired, after_expiry).is_empty());
    }

    #[test]
    fn session_round_trips_lines_and_reports_exit() {
        let remembered = Arc::new(Mutex::new(Vec::new()));
        let statuses = Arc::new(Mutex::new(Vec::new()));
        let session = spawn("head -n 2", remembered.clone(), statuses.clone());
        assert_eq!(*remembered.lock().unwrap(), ["conv"]);
        session
            .with_provider(|p, _, out| p.send("one", &[], out))
            .unwrap();
        session
            .with_provider(|p, _, out| p.send("two", &[], out))
            .unwrap();

        let snapshot = wait_for(&session, |s| matches!(s.status, ChatStatus::Exited { .. }));
        assert_eq!(snapshot.generation, 7);
        let texts: Vec<_> = snapshot.items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, ["one", "two"]);
        assert_eq!(snapshot.status, ChatStatus::Exited { code: Some(0) });
        assert_eq!(
            *statuses.lock().unwrap(),
            [ChatStatus::Idle, ChatStatus::Exited { code: Some(0) }]
        );
        assert!(session
            .with_provider(|p, _, out| p.send("late", &[], out))
            .is_err());
    }

    const BASH_REQUEST: &str = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm x"}}}"#;

    pub(super) fn silent() -> Notify {
        Arc::new(|_| {})
    }

    fn unattended(timeout: Duration, default: PendingDefault) -> Option<PendingResolution> {
        Some(PendingResolution { timeout, default })
    }

    fn claude_shared(pending_resolution: Option<PendingResolution>) -> Shared {
        let mut snapshot = ChatSnapshot::new(1);
        snapshot.status = ChatStatus::Idle;
        let mut shared = Shared::new(
            Box::new(claude::ClaudeProvider::new("s1".into())),
            snapshot,
            Default::default(),
        );
        shared.pending_resolution = pending_resolution;
        shared
    }

    fn receive_line(shared: &mut Shared, line: &str) {
        let mut out = ProviderOutput::default();
        let Shared {
            provider, snapshot, ..
        } = shared;
        provider.handle_line(line, snapshot, &mut out);
        shared.commit(out, &drop, &silent());
    }

    fn resolve_at(shared: &mut Shared, at: Instant) {
        shared.resolve_unanswered(at, &drop, &silent());
    }

    #[test]
    fn providers_may_leave_unattended_requests_undecided() {
        assert!(Echo::default()
            .unattended_response(PendingDefault::Deny)
            .decision
            .is_none());
    }

    #[test]
    fn unanswered_requests_resolve_with_the_default_after_the_timeout() {
        let mut shared = claude_shared(unattended(Duration::from_secs(60), PendingDefault::Deny));
        receive_line(&mut shared, BASH_REQUEST);
        receive_line(&mut shared, BASH_REQUEST);
        resolve_at(&mut shared, Instant::now());
        assert_eq!(shared.snapshot.pending.len(), 1);
        assert!(shared.snapshot.unanswered.is_empty());

        let request = shared.snapshot.pending[0].clone();
        resolve_at(&mut shared, Instant::now() + Duration::from_secs(61));
        assert!(shared.snapshot.pending.is_empty());
        assert!(shared.pending_deadlines.is_empty());
        assert_eq!(
            shared.snapshot.unanswered,
            [UnansweredRequest {
                request,
                resolution: PendingDefault::Deny,
            }]
        );
        let json = serde_json::to_value(&shared.snapshot).unwrap();
        assert_eq!(json["unanswered"][0]["resolution"], "deny");
        assert_eq!(json["unanswered"][0]["request"]["kind"], "approval");
    }

    #[test]
    fn denied_tool_calls_are_kept_once_and_stay_out_of_the_webview() {
        let mut shared = claude_shared(None);
        let result = r#"{"type":"result","permission_denials":[{"tool_name":"Bash","tool_use_id":"tu1","tool_input":{"command":"gh pr list"}}]}"#;
        receive_line(&mut shared, result);
        receive_line(&mut shared, result);
        assert_eq!(shared.snapshot.denied.len(), 1);
        assert_eq!(shared.snapshot.denied[0].tool, "Bash");
        let json = serde_json::to_value(&shared.snapshot).unwrap();
        assert!(json.get("denied").is_none());
    }

    #[test]
    fn interactive_requests_wait_for_the_user() {
        let mut shared = claude_shared(None);
        receive_line(&mut shared, BASH_REQUEST);
        resolve_at(&mut shared, Instant::now() + Duration::from_secs(86_400));
        assert_eq!(shared.snapshot.pending.len(), 1);
        assert!(shared.pending_deadlines.is_empty());
        let json = serde_json::to_value(&shared.snapshot).unwrap();
        assert!(json.get("unanswered").is_none());
    }

    #[test]
    fn the_watcher_resolves_requests_until_the_session_ends() {
        let mut shared = claude_shared(unattended(Duration::ZERO, PendingDefault::Allow));
        receive_line(&mut shared, BASH_REQUEST);
        let shared = Arc::new(Mutex::new(shared));
        let watcher = {
            let shared = shared.clone();
            thread::spawn(move || watch_unanswered(&shared, Duration::ZERO, &drop, &silent()))
        };
        let deadline = Instant::now() + SETTLE_DEADLINE;
        while shared.lock().unwrap().snapshot.unanswered.is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            shared.lock().unwrap().snapshot.unanswered[0].resolution,
            PendingDefault::Allow
        );
        shared.lock().unwrap().snapshot.status = ChatStatus::Exited { code: None };
        watcher.join().unwrap();
    }

    #[test]
    fn unattended_sessions_resolve_requests_from_the_agent() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &format!("printf '%s\\n' '{BASH_REQUEST}'; sleep 5")]);
        let setup = SessionSetup {
            agent: "claude".into(),
            generation: 1,
            turns: Default::default(),
            remember: Arc::new(drop),
            notify: Arc::new(|_| {}),
            pending_resolution: unattended(Duration::ZERO, PendingDefault::Deny),
            questions: None,
            idle: None,
        };
        let session = ChatSession::spawn(
            command,
            Box::new(claude::ClaudeProvider::new("s1".into())),
            setup,
        )
        .unwrap();
        let snapshot = wait_for(&session, |snapshot| !snapshot.unanswered.is_empty());
        assert!(snapshot.pending.is_empty());
        assert_eq!(snapshot.unanswered[0].request.id, "r1");
        session.terminate();
    }

    #[test]
    fn notifies_when_background_agents_start_and_stop() {
        let notified = Arc::new(Mutex::new(Vec::new()));
        let notify: Notify = {
            let notified = notified.clone();
            Arc::new(move |activity: ChatActivity| {
                notified
                    .lock()
                    .unwrap()
                    .push((activity.status, activity.background_agents))
            })
        };
        let mut shared = Shared::new(
            Box::new(Echo::default()),
            ChatSnapshot::new(1),
            Default::default(),
        );
        let commit = |shared: &mut Shared, status: ChatStatus, background_agents: Option<bool>| {
            let mut out = ProviderOutput {
                background_agents,
                ..Default::default()
            };
            out.status(status);
            shared.commit(out, &drop, &notify);
        };
        commit(&mut shared, ChatStatus::Busy, Some(true));
        commit(&mut shared, ChatStatus::Idle, Some(true));
        commit(&mut shared, ChatStatus::Idle, None);
        commit(&mut shared, ChatStatus::Idle, Some(false));
        assert_eq!(
            *notified.lock().unwrap(),
            [
                (ChatStatus::Busy, false),
                (ChatStatus::Busy, true),
                (ChatStatus::Idle, true),
                (ChatStatus::Idle, false)
            ]
        );
        let info = serde_json::to_value(ChatInfo {
            session_id: "s1".into(),
            owner: owner("t1", "claude", ChatOrigin::User),
            activity: shared.activity(),
        })
        .unwrap();
        assert_eq!(
            info,
            serde_json::json!({ "sessionId": "s1", "taskId": "t1", "agent": "claude", "origin": "user", "status": { "kind": "idle" }, "waiting": false, "backgroundAgents": false })
        );
    }

    #[test]
    fn broadcasts_turn_errors_and_recovery_even_while_idle() {
        let notified = Arc::new(Mutex::new(Vec::new()));
        let notify: Notify = {
            let notified = notified.clone();
            Arc::new(move |activity: ChatActivity| {
                notified.lock().unwrap().push(activity.has_error);
            })
        };
        let mut shared = Shared::new(
            Box::new(Echo::default()),
            ChatSnapshot::new(1),
            Default::default(),
        );
        shared.snapshot.status = ChatStatus::Idle;
        let mut out = ProviderOutput::default();
        out.upsert(ChatItem::new(
            "error",
            ItemKind::Error,
            "Insufficient credits",
        ));
        shared.commit(out, &drop, &notify);
        assert_eq!(*notified.lock().unwrap(), [true]);
        let info = serde_json::to_value(shared.activity()).unwrap();
        assert_eq!(info["hasError"], true);
        assert_eq!(info["status"]["kind"], "idle");
        assert!(info.get("limitResetsAt").is_none());

        let mut out = ProviderOutput::default();
        out.upsert(
            ChatItem::new("limit", ItemKind::Error, "Usage limit reached")
                .with_limit_resets_at(Some(1_790_900_000)),
        );
        shared.commit(out, &drop, &notify);
        let info = serde_json::to_value(shared.activity()).unwrap();
        assert_eq!(info["limitResetsAt"], 1_790_900_000);

        let mut out = ProviderOutput::default();
        out.upsert(ChatItem::new("user", ItemKind::User, "Try again"));
        shared.commit(out, &drop, &notify);
        assert_eq!(*notified.lock().unwrap(), [true, true, false]);
    }

    #[test]
    fn notifies_when_a_request_starts_and_stops_waiting() {
        use model::{DetailFormat, PendingKind, PendingRequest};
        let notified = Arc::new(Mutex::new(Vec::new()));
        let notify: Notify = {
            let notified = notified.clone();
            Arc::new(move |activity: ChatActivity| {
                notified.lock().unwrap().push((
                    activity.status,
                    activity.waiting,
                    activity.approval,
                ))
            })
        };
        let request = |id: &str, kind| PendingRequest {
            id: id.into(),
            title: "Pick one".into(),
            detail: None,
            format: DetailFormat::Text,
            kind,
        };
        let mut shared = Shared::new(
            Box::new(Echo::default()),
            ChatSnapshot::new(1),
            Default::default(),
        );
        let mut out = ProviderOutput::default();
        out.event(ChatEvent::Status {
            status: ChatStatus::Busy,
        });
        out.event(ChatEvent::Pending {
            request: request("q1", PendingKind::Unsupported),
        });
        out.event(ChatEvent::Resolved { id: "q1".into() });
        out.event(ChatEvent::Pending {
            request: request(
                "a1",
                PendingKind::Approval {
                    decisions: Vec::new(),
                    feedback: false,
                    editable_plan: false,
                },
            ),
        });
        out.event(ChatEvent::Resolved { id: "a1".into() });
        shared.commit(out, &drop, &notify);
        assert_eq!(
            *notified.lock().unwrap(),
            [
                (ChatStatus::Busy, false, false),
                (ChatStatus::Busy, true, false),
                (ChatStatus::Busy, false, false),
                (ChatStatus::Busy, true, true),
                (ChatStatus::Busy, false, false)
            ]
        );
    }

    #[test]
    fn stderr_explains_a_failed_start() {
        let session = spawn(
            "echo 'not logged in' >&2; exit 2",
            Arc::default(),
            Arc::default(),
        );
        let snapshot = wait_for(&session, |s| !s.status.is_live());
        assert_eq!(
            snapshot.status,
            ChatStatus::Failed {
                message: "not logged in".into()
            }
        );
    }

    #[test]
    fn stderr_that_trails_the_exit_still_explains_the_failure() {
        let session = spawn(
            "(exec 1>&-; sleep 0.3; echo 'not logged in' >&2) & exit 2",
            Arc::default(),
            Arc::default(),
        );
        let snapshot = wait_for(&session, |s| !s.status.is_live());
        assert_eq!(
            snapshot.status,
            ChatStatus::Failed {
                message: "not logged in".into()
            }
        );
    }

    #[test]
    fn terminate_kills_the_agent_without_reporting_a_failure() {
        let fixture = checkpoints::tests::Fixture::new(1);
        let statuses = Arc::new(Mutex::new(Vec::new()));
        let session = spawn("sleep 60", Arc::default(), statuses.clone());
        let before = {
            let mut state = session.shared.lock().unwrap();
            state.turns = fixture_turns(&fixture, fixture.folders.clone());
            state.turns.start_turn();
            state
                .turns
                .attach(&mut ChatItem::new("stopped-turn", ItemKind::User, "stop"));
            state.turns.turn_checkpoint().unwrap().to_string()
        };
        std::fs::write(fixture.file(0, "file.txt"), "changes before stop").unwrap();
        session.terminate();
        let turn = fixture.store.find_turn("conv", "stopped-turn").unwrap();
        assert_eq!(turn.before, before);
        assert_eq!(turn.after, fixture.store.capture(&fixture.folders).unwrap());
        let snapshot = wait_for(&session, |_| true);
        assert_eq!(snapshot.status, ChatStatus::Exited { code: None });
        thread::sleep(Duration::from_millis(100));
        assert_eq!(*statuses.lock().unwrap(), [ChatStatus::Idle]);
    }

    #[test]
    fn a_terminated_session_reads_as_exited_while_another_thread_holds_it() {
        let session = spawn("sleep 60", Arc::default(), Arc::default());
        assert!(session.status().is_live());
        session.terminate();
        let _held = session.shared.lock().unwrap();
        assert_eq!(session.status(), ChatStatus::Exited { code: None });
    }

    #[test]
    fn detach_ignores_an_older_generation() {
        let session = spawn("sleep 60", Arc::default(), Arc::default());
        session.attach(Channel::new(|_| Ok(())));
        session.detach(6);
        assert!(session.shared.lock().unwrap().sink.is_attached());
        session.detach(7);
        assert!(!session.shared.lock().unwrap().sink.is_attached());
        session.terminate();
    }

    #[test]
    fn streaming_deltas_reach_the_pane_once_the_batch_window_closes() {
        let session = spawn("sleep 60", Arc::default(), Arc::default());
        let (sent, received) = std::sync::mpsc::channel();
        session.attach(Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(json) = body {
                let _ = sent.send(json);
            }
            Ok(())
        }));
        let queued_at = Instant::now();
        let mut state = session.shared.lock().unwrap();
        let Shared { sink, snapshot, .. } = &mut *state;
        sink.push(
            ChatEvent::Delta {
                id: "a".into(),
                field: model::DeltaField::Text,
                delta: "Hi".into(),
            },
            snapshot,
            queued_at,
        );
        drop(state);

        let batch = received.recv_timeout(Duration::from_secs(5)).unwrap();

        assert!(queued_at.elapsed() >= live::BATCH_WINDOW);
        assert!(queued_at.elapsed() < live::IDLE_WAIT);
        let batch: serde_json::Value = serde_json::from_str(&batch).unwrap();
        assert_eq!(batch["generation"], 7);
        assert_eq!(batch["events"][0]["delta"], "Hi");
        session.terminate();
    }

    #[test]
    fn command_output_reaches_the_pane_only_for_rows_it_expands() {
        let session = spawn("sleep 60", Arc::default(), Arc::default());
        session.shared.lock().unwrap().snapshot.items =
            vec![ChatItem::new("c", ItemKind::Command, "").with_detail(Some("ok".into()))];
        let (sent, received) = std::sync::mpsc::channel();
        let attached = session.attach(Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(json) = body {
                let _ = sent.send(json);
            }
            Ok(())
        }));
        assert_eq!(attached.items[0].detail, None);
        assert_eq!(attached.items[0].detail_length, Some(2));

        session.expand(6, "c", Some(DetailView::Tail));
        session.expand(7, "c", Some(DetailView::Tail));

        let batch = received.recv_timeout(Duration::from_secs(5)).unwrap();
        let batch: serde_json::Value = serde_json::from_str(&batch).unwrap();
        assert_eq!(batch["events"].as_array().unwrap().len(), 1);
        assert_eq!(batch["events"][0]["item"]["detail"], "ok");
        assert!(received.try_recv().is_err());
        session.terminate();
    }

    #[test]
    fn earlier_history_reaches_the_pane_of_the_current_generation() {
        let session = spawn("sleep 60", Arc::default(), Arc::default());
        session.shared.lock().unwrap().snapshot.items = (0..6)
            .map(|turn| ChatItem::new(format!("u{turn}"), ItemKind::User, "prompt"))
            .collect();
        let (sent, received) = std::sync::mpsc::channel();
        let attached = session.attach(Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(json) = body {
                let _ = sent.send(json);
            }
            Ok(())
        }));
        assert_eq!((attached.items.len(), attached.earlier), (3, 3));

        session.load_earlier(6);
        session.load_earlier(7);

        let batch = received.recv_timeout(Duration::from_secs(5)).unwrap();
        let batch: serde_json::Value = serde_json::from_str(&batch).unwrap();
        assert_eq!(batch["events"][0]["type"], "earlier");
        assert_eq!(batch["events"][0]["items"][0]["id"], "u0");
        assert!(received.try_recv().is_err());
        session.terminate();
    }

    #[test]
    fn checkpoints_remain_bound_after_streaming_and_forking_existing_messages() {
        let dir = std::env::temp_dir().join(format!("wtm-chat-binding-{}", uuid::Uuid::new_v4()));
        let checkpoint = uuid::Uuid::new_v4().to_string();
        let session = spawn("sleep 60", Arc::default(), Arc::default());
        {
            let mut state = session.shared.lock().unwrap();
            state.turns = turns::TurnTracker::new(
                checkpoints::Checkpoints::new(&dir),
                Vec::new(),
                Some("conv".into()),
            );
            state.turns.open_turn(checkpoint.clone());
            let mut out = ProviderOutput::default();
            out.upsert(ChatItem::new("user-1", ItemKind::User, "hello"));
            state.commit(out, &*session.remember, &session.notify);
            assert_eq!(
                state.snapshot.items[0].checkpoint.as_deref(),
                Some(checkpoint.as_str())
            );
            let mut out = ProviderOutput::default();
            out.upsert(ChatItem::new("user-1", ItemKind::User, "hello"));
            state.commit(out, &*session.remember, &session.notify);
            assert_eq!(
                state.snapshot.items[0].checkpoint.as_deref(),
                Some(checkpoint.as_str())
            );
            let mut out = ProviderOutput {
                conversation: Some("fork".into()),
                ..Default::default()
            };
            out.event(ChatEvent::Items {
                items: vec![ChatItem::new("user-1", ItemKind::User, "hello")],
            });
            state.commit(out, &*session.remember, &session.notify);
            assert_eq!(
                state.snapshot.items[0].checkpoint.as_deref(),
                Some(checkpoint.as_str())
            );
        }
        assert_eq!(
            checkpoints::Checkpoints::new(&dir).find("fork", "user-1"),
            Some(checkpoint)
        );
        session.terminate();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn captures_user_edits_between_turns_and_keeps_before_and_after_even_when_a_turn_fails() {
        let fixture = checkpoints::tests::Fixture::new(1);
        std::fs::write(fixture.file(0, "user-notes.txt"), "user baseline").unwrap();
        let mut shared = checkpoint_session(
            &fixture,
            Box::new(claude::ClaudeProvider::new("conv".into())),
        );
        let first = send_checkpoint_message(&mut shared, "first turn").unwrap();
        let before_first = shared
            .snapshot
            .item(&first)
            .unwrap()
            .checkpoint
            .clone()
            .unwrap();
        std::fs::write(fixture.file(0, "file.txt"), "first turn result").unwrap();
        std::fs::write(fixture.file(0, "agent-first.txt"), "created in first turn").unwrap();
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "type": "result", "is_error": false }),
        );
        let first_turn = fixture.store.find_turn("conv", &first).unwrap();
        assert_eq!(first_turn.before, before_first);
        assert_eq!(
            first_turn.after,
            fixture.store.capture(&fixture.folders).unwrap()
        );
        assert_ne!(first_turn.before, first_turn.after);

        std::fs::write(
            fixture.file(0, "file.txt"),
            "first turn result plus user edits",
        )
        .unwrap();
        std::fs::write(
            fixture.file(0, "user-notes.txt"),
            "user edits between turns",
        )
        .unwrap();
        std::fs::write(fixture.file(0, "user-between.bin"), [0, 255, 42]).unwrap();
        std::fs::write(
            fixture.file(0, ".gitignore"),
            "ignored.txt\nuser-notes.txt\n",
        )
        .unwrap();
        let second = send_checkpoint_message(&mut shared, "second turn").unwrap();
        let before_second = shared
            .snapshot
            .item(&second)
            .unwrap()
            .checkpoint
            .clone()
            .unwrap();
        assert_ne!(before_second, first_turn.after);
        std::fs::write(fixture.file(0, "file.txt"), "second turn result").unwrap();
        std::fs::write(
            fixture.file(0, "user-notes.txt"),
            "changed during second turn",
        )
        .unwrap();
        std::fs::write(
            fixture.file(0, "agent-second.txt"),
            "created in failed turn",
        )
        .unwrap();
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "type": "result", "is_error": true, "result": "Bash failed" }),
        );
        let second_turn = fixture.store.find_turn("conv", &second).unwrap();
        assert_eq!(second_turn.before, before_second);
        assert_eq!(
            second_turn.after,
            fixture
                .store
                .capture_following(&fixture.folders, Some(&before_second))
                .unwrap()
        );
        assert_eq!(
            shared.turns.last_checkpoint(),
            Some(second_turn.after.as_str())
        );
        assert_eq!(shared.snapshot.status, ChatStatus::Idle);
        assert!(shared.turns.turn_checkpoint().is_none());
        let mut resumed = checkpoint_session(
            &fixture,
            Box::new(claude::ClaudeProvider::new("conv".into())),
        );
        let mut history = ProviderOutput::default();
        history.event(ChatEvent::Items {
            items: shared.snapshot.items.clone(),
        });
        let notify: Notify = Arc::new(|_| {});
        resumed.commit(history, &drop, &notify);
        assert_eq!(
            resumed.turns.last_checkpoint(),
            Some(second_turn.after.as_str())
        );
        let next = send_checkpoint_message(&mut resumed, "after restart").unwrap();
        assert_eq!(
            resumed.snapshot.item(&next).unwrap().checkpoint.as_ref(),
            Some(&second_turn.after)
        );
        let preview = fixture.store.preview(&second_turn.before).unwrap();
        fixture
            .store
            .restore(&second_turn.before, &preview.token)
            .unwrap();
        assert_eq!(
            std::fs::read(fixture.file(0, "file.txt")).unwrap(),
            b"first turn result plus user edits"
        );
        assert_eq!(
            std::fs::read(fixture.file(0, "user-notes.txt")).unwrap(),
            b"user edits between turns"
        );
        assert_eq!(
            std::fs::read(fixture.file(0, "user-between.bin")).unwrap(),
            [0, 255, 42]
        );
        assert!(!fixture.file(0, "agent-second.txt").exists());
        assert!(fixture.file(0, "agent-first.txt").exists());
        let reloaded = checkpoints::Checkpoints::new(&fixture.dir.join("app-data"));
        assert_eq!(reloaded.find_turn("conv", &first), Some(first_turn));
        assert_eq!(reloaded.find_turn("conv", &second), Some(second_turn));
    }

    #[test]
    fn queued_claude_turns_close_unfinished_reasoning_before_the_next_turn() {
        let mut shared = Shared::new(
            Box::new(claude::ClaudeProvider::new("conv".into())),
            ChatSnapshot::new(1),
            Default::default(),
        );
        send_checkpoint_message(&mut shared, "first");
        for event in [
            serde_json::json!({ "type": "message_start", "message": { "id": "m1" } }),
            serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking" } }),
        ] {
            feed_checkpoint_line(
                &mut shared,
                serde_json::json!({ "type": "stream_event", "event": event }),
            );
        }
        let mut background = ProviderOutput::default();
        background.upsert(
            ChatItem::new("background", ItemKind::Reasoning, "")
                .with_status("inProgress")
                .with_parent(Some("agent")),
        );
        let notify: Notify = Arc::new(|_| {});
        shared.commit(background, &drop, &notify);
        send_checkpoint_message(&mut shared, "queued");
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "type": "result", "is_error": true }),
        );
        assert_eq!(shared.snapshot.status, ChatStatus::Busy);
        let reasoning = shared.snapshot.item("m1:0").unwrap();
        assert_eq!(reasoning.status.as_deref(), Some("completed"));
        let duration = reasoning.duration_ms;
        assert!(duration.is_some());
        assert_eq!(
            shared
                .snapshot
                .item("background")
                .unwrap()
                .status
                .as_deref(),
            Some("inProgress")
        );
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "type": "result", "is_error": false }),
        );
        assert_eq!(shared.snapshot.item("m1:0").unwrap().duration_ms, duration);
    }

    #[test]
    fn queued_claude_messages_capture_the_previous_turn_end_and_reuse_unchanged_states() {
        let fixture = checkpoints::tests::Fixture::new(1);
        let mut shared = checkpoint_session(
            &fixture,
            Box::new(claude::ClaudeProvider::new("conv".into())),
        );
        let first = send_checkpoint_message(&mut shared, "first").unwrap();
        let first_before = shared
            .snapshot
            .item(&first)
            .unwrap()
            .checkpoint
            .clone()
            .unwrap();
        std::fs::write(fixture.file(0, "file.txt"), "first turn changes").unwrap();
        let queued = send_checkpoint_message(&mut shared, "queued").unwrap();
        assert_eq!(shared.turns.turn_checkpoint(), Some(first_before.as_str()));
        assert_eq!(
            shared.snapshot.item(&queued).unwrap().status.as_deref(),
            Some("queued")
        );
        assert!(shared.snapshot.item(&queued).unwrap().checkpoint.is_none());
        assert!(fixture.store.find("conv", &queued).is_none());
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "type": "result", "is_error": false }),
        );
        let first_turn = fixture.store.find_turn("conv", &first).unwrap();
        assert_eq!(
            shared.snapshot.item(&queued).unwrap().checkpoint.as_deref(),
            Some(first_turn.after.as_str())
        );
        assert!(shared.snapshot.item(&queued).unwrap().status.is_none());
        assert_eq!(shared.snapshot.status, ChatStatus::Busy);
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "type": "result", "is_error": false }),
        );
        let queued_turn = fixture.store.find_turn("conv", &queued).unwrap();
        assert_eq!(queued_turn.before, first_turn.after);
        assert_eq!(queued_turn.after, queued_turn.before);
        assert_eq!(shared.snapshot.status, ChatStatus::Idle);
        let third = send_checkpoint_message(&mut shared, "unchanged next turn").unwrap();
        assert_eq!(
            shared.snapshot.item(&third).unwrap().checkpoint.as_deref(),
            Some(queued_turn.after.as_str())
        );
    }

    fn codex_session_with_questions(fixture: &checkpoints::tests::Fixture) -> Shared {
        let mut shared = checkpoint_session(
            fixture,
            Box::new(codex::CodexProvider::new(
                fixture.folders[0].clone(),
                Vec::new(),
                Some("conv".into()),
            )),
        );
        shared.questions = Some(questions::QuestionLog::new(&fixture.dir.join("app-data")));
        let mut out = ProviderOutput::default();
        shared.provider.start(&mut out);
        let notify: Notify = Arc::new(|_| {});
        shared.commit(out, &drop, &notify);
        feed_checkpoint_line(&mut shared, serde_json::json!({ "id": 1, "result": {} }));
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "id": 2, "result": { "account": {} } }),
        );
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "id": 5, "result": { "thread": { "id": "conv", "status": { "type": "idle" }, "turns": [
                { "id": "t0", "items": [
                    { "type": "userMessage", "id": "u0", "content": [{ "type": "text", "text": "hi" }] },
                    { "type": "agentMessage", "id": "a0", "text": "which?" },
                    { "type": "agentMessage", "id": "a1", "text": "done" },
                ] },
            ] } } }),
        );
        shared
    }

    #[test]
    fn codex_questions_reappear_with_their_answers_when_the_conversation_reopens() {
        let fixture = checkpoints::tests::Fixture::new(1);
        let mut shared = codex_session_with_questions(&fixture);
        shared.snapshot.items.truncate(2);
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "id": "q", "method": "item/tool/requestUserInput", "params": { "threadId": "conv", "itemId": "call_q", "questions": [
                { "id": "color", "header": "Color", "question": "Pick one", "options": [] },
            ] } }),
        );
        let mut out = ProviderOutput::default();
        let response = ChatResponse {
            answers: HashMap::from([("color".to_string(), vec!["Red".to_string()])]),
            ..Default::default()
        };
        shared
            .provider
            .respond("q", &response, &shared.snapshot, &mut out)
            .unwrap();
        let notify: Notify = Arc::new(|_| {});
        shared.commit(out, &drop, &notify);

        let reopened = codex_session_with_questions(&fixture);
        let ids: Vec<&str> = reopened
            .snapshot
            .items
            .iter()
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(ids, ["u0", "a0", "call_q", "a1"]);
        let question = reopened.snapshot.item("call_q").unwrap();
        assert_eq!(question.status.as_deref(), Some("completed"));
        assert_eq!(question.questions[0].answer.as_deref(), Some("Red"));
    }

    #[test]
    fn codex_steered_messages_share_turn_boundaries_and_interrupted_turns_keep_the_final_state() {
        let fixture = checkpoints::tests::Fixture::new(1);
        let mut shared = checkpoint_session(
            &fixture,
            Box::new(codex::CodexProvider::new(
                fixture.folders[0].clone(),
                Vec::new(),
                None,
            )),
        );
        let mut out = ProviderOutput::default();
        shared.provider.start(&mut out);
        let notify: Notify = Arc::new(|_| {});
        shared.commit(out, &drop, &notify);
        feed_checkpoint_line(&mut shared, serde_json::json!({ "id": 1, "result": {} }));
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "id": 2, "result": { "account": {} } }),
        );
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "id": 5, "result": { "thread": { "id": "conv", "status": { "type": "idle" }, "turns": [] } } }),
        );
        send_checkpoint_message(&mut shared, "start");
        let before = shared.turns.turn_checkpoint().unwrap().to_string();
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "method": "turn/started", "params": { "threadId": "conv", "turn": { "id": "turn-1" } } }),
        );
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "method": "item/started", "params": { "threadId": "conv", "turnId": "turn-1", "item": { "type": "userMessage", "id": "user-1", "content": [{ "type": "text", "text": "start" }] } } }),
        );
        std::fs::write(fixture.file(0, "file.txt"), "changes before steering").unwrap();
        let mut steer = ProviderOutput::default();
        shared
            .provider
            .steer("steer this turn", &mut steer)
            .unwrap();
        shared.commit(steer, &drop, &notify);
        assert_eq!(shared.turns.turn_checkpoint(), Some(before.as_str()));
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "method": "item/started", "params": { "threadId": "conv", "turnId": "turn-1", "item": { "type": "userMessage", "id": "user-2", "content": [{ "type": "text", "text": "steer" }] } } }),
        );
        std::fs::write(
            fixture.file(0, "shell-created.txt"),
            "Bash edits before interrupt",
        )
        .unwrap();
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({ "method": "turn/completed", "params": { "threadId": "conv", "turn": { "id": "turn-1", "status": "interrupted" } } }),
        );
        let first = fixture.store.find_turn("conv", "user-1").unwrap();
        assert_eq!(first.before, before);
        assert_eq!(
            first.after,
            fixture.store.capture(&fixture.folders).unwrap()
        );
        assert_eq!(
            fixture.store.find_turn("conv", "user-2"),
            Some(first.clone())
        );
        assert_eq!(shared.snapshot.status, ChatStatus::Idle);
        let mut fork = ProviderOutput {
            conversation: Some("fork".into()),
            ..Default::default()
        };
        fork.event(ChatEvent::Items {
            items: vec![shared.snapshot.item("user-1").unwrap().clone()],
        });
        shared.commit(fork, &drop, &notify);
        assert_eq!(fixture.store.find_turn("fork", "user-1"), Some(first));
    }

    #[test]
    fn agent_message_ids_share_the_checkpoints_of_the_messages_they_name() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = checkpoints::tests::Fixture::new(1);
        let mut shared = checkpoint_session(&fixture, Box::new(Echo::default()));
        let notify: Notify = Arc::new(|_| {});
        let alias = |item: &str, agent: &str| ProviderOutput {
            agent_ids: vec![(item.into(), agent.into())],
            ..Default::default()
        };
        let mut sent = ProviderOutput {
            starts_turn: true,
            ..Default::default()
        };
        sent.upsert(ChatItem::new("sent", ItemKind::User, "hi"));
        shared.commit(sent, &drop, &notify);
        shared.commit(alias("sent", "during"), &drop, &notify);
        std::fs::write(fixture.file(0, "file.txt"), "changed by the turn").unwrap();
        let ended = ProviderOutput {
            completes_turn: true,
            ..alias("sent", "after")
        };
        shared.commit(ended, &drop, &notify);

        let store = &fixture.store;
        let turn = store.find_turn("conv", "sent").unwrap();
        for agent in ["during", "after"] {
            assert_eq!(store.find("conv", agent), store.find("conv", "sent"));
            assert_eq!(store.find_turn("conv", agent).as_ref(), Some(&turn));
        }
        shared.commit(alias("unknown", "none"), &drop, &notify);
        assert_eq!(store.find("conv", "none"), None);

        let directory = fixture.dir.join("app-data/chat-checkpoints");
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();
        shared.commit(alias("sent", "unwritable"), &drop, &notify);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(store.find("conv", "unwritable"), None);
        shared.turns.disable_checkpoints();
        shared.commit(alias("sent", "disabled"), &drop, &notify);
        assert_eq!(store.find("conv", "disabled"), None);
    }

    #[test]
    fn messages_a_fork_copied_under_new_ids_keep_their_checkpoints() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = checkpoints::tests::Fixture::new(1);
        let store = &fixture.store;
        let checkpoint = store.capture(&fixture.folders).unwrap();
        let turn = checkpoints::TurnCheckpoints {
            before: checkpoint.clone(),
            after: checkpoint.clone(),
        };
        store.bind("conv", "msg_u1", &checkpoint).unwrap();
        store.bind_turn("conv", "msg_u1", &turn).unwrap();
        let tracker = |conversation: Option<&str>| {
            turns::TurnTracker::new(
                checkpoints::Checkpoints::new(&fixture.dir.join("app-data")),
                fixture.folders.clone(),
                conversation.map(String::from),
            )
        };
        let copied = [
            ("msg_u1".to_string(), "msg_c1".to_string()),
            ("msg_a1".to_string(), "msg_c2".to_string()),
        ];
        tracker(Some("fork")).carry("conv", &copied).unwrap();
        assert_eq!(store.find("fork", "msg_c1"), Some(checkpoint));
        assert_eq!(store.find_turn("fork", "msg_c1"), Some(turn));
        assert_eq!(store.find("fork", "msg_c2"), None);
        tracker(None).carry("conv", &copied).unwrap();

        let directory = fixture.dir.join("app-data/chat-checkpoints");
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();
        let unwritable = tracker(Some("unwritable")).carry("conv", &copied);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(unwritable.is_err());
    }

    #[test]
    fn checkpoint_failures_do_not_invent_history_and_fork_copy_failures_keep_the_source() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = checkpoints::tests::Fixture::new(1);
        let mut shared = checkpoint_session(
            &fixture,
            Box::new(claude::ClaudeProvider::new("conv".into())),
        );
        shared.turns = fixture_turns(&fixture, vec![fixture.dir.to_string_lossy().into_owned()]);
        let item = send_checkpoint_message(&mut shared, "without a checkpoint").unwrap();
        assert!(shared.snapshot.item(&item).unwrap().checkpoint.is_none());
        assert!(shared
            .provider
            .fork(&item, &mut ProviderOutput::default())
            .is_err());
        shared.turns = fixture_turns(&fixture, fixture.folders.clone());
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({"type":"result", "is_error":false}),
        );
        let item = send_checkpoint_message(&mut shared, "checkpointed turn").unwrap();
        let before = shared.turns.turn_checkpoint().unwrap().to_string();
        let turn = checkpoints::TurnCheckpoints {
            before: before.clone(),
            after: before.clone(),
        };
        fixture.store.bind_turn("conv", &item, &turn).unwrap();
        let directory = fixture.dir.join("app-data/chat-checkpoints");
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();
        let notify: Notify = Arc::new(|_| {});
        let mut duplicate = ProviderOutput::default();
        duplicate.upsert(shared.snapshot.item(&item).unwrap().clone());
        shared.commit(duplicate, &drop, &notify);
        feed_checkpoint_line(
            &mut shared,
            serde_json::json!({"type":"result", "is_error":false}),
        );
        let mut fork = ProviderOutput {
            conversation: Some("fork".into()),
            ..Default::default()
        };
        fork.event(ChatEvent::Items {
            items: vec![
                ChatItem::new(&item, ItemKind::User, "checkpointed turn"),
                ChatItem::new("unknown", ItemKind::User, "unmapped history"),
            ],
        });
        shared.commit(fork, &drop, &notify);
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(fixture.store.find_turn("conv", &item), Some(turn));
        assert!(fixture.store.find("fork", &item).is_none());
        assert_eq!(
            shared.snapshot.item(&item).unwrap().checkpoint.as_ref(),
            Some(&before)
        );
        assert!(shared
            .snapshot
            .item("unknown")
            .unwrap()
            .checkpoint
            .is_none());
        let (sender, receiver) = std::sync::mpsc::channel();
        shared.history_reply = Some(sender);
        shared.commit(
            ProviderOutput {
                history_result: Some(Ok(())),
                ..Default::default()
            },
            &drop,
            &notify,
        );
        assert_eq!(receiver.recv().unwrap(), Ok(()));
        let mut initializing = checkpoint_session(
            &fixture,
            Box::new(claude::ClaudeProvider::new("conv".into())),
        );
        initializing.turns = turns::TurnTracker::new(
            checkpoints::Checkpoints::new(&fixture.dir.join("app-data")),
            fixture.folders.clone(),
            None,
        );
        let unbound =
            send_checkpoint_message(&mut initializing, "initializing conversation").unwrap();
        assert!(initializing
            .snapshot
            .item(&unbound)
            .unwrap()
            .checkpoint
            .is_none());
        feed_checkpoint_line(
            &mut initializing,
            serde_json::json!({"type":"result", "is_error":false}),
        );
        let mut replay = ProviderOutput::default();
        replay.event(ChatEvent::Items {
            items: vec![ChatItem::new(
                "replayed",
                ItemKind::User,
                "existing history",
            )],
        });
        initializing.commit(replay, &drop, &notify);
        assert!(initializing
            .snapshot
            .item("replayed")
            .unwrap()
            .checkpoint
            .is_none());
    }

    #[test]
    fn stopped_sessions_ignore_late_agent_output() {
        let fixture = checkpoints::tests::Fixture::new(1);
        let ready = fixture.dir.join("ready");
        let go = fixture.dir.join("go");
        let script = format!(
            "while [ ! -f '{}' ]; do sleep 0.01; done; echo late; touch '{}'; sleep 60",
            go.display(),
            ready.display()
        );
        let session = spawn(&script, Arc::default(), Arc::default());
        session.shared.lock().unwrap().snapshot.status = ChatStatus::Exited { code: None };
        std::fs::write(go, "go").unwrap();
        let deadline = Instant::now() + SETTLE_DEADLINE;
        while !ready.exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        session.terminate();
        assert!(session.shared.lock().unwrap().snapshot.items.is_empty());
    }

    fn owner(task: &str, agent: &str, origin: ChatOrigin) -> ChatOwner {
        ChatOwner {
            task_id: task.into(),
            agent: agent.into(),
            tab: None,
            origin,
        }
    }

    fn register(registry: &ChatRegistry, id: &str, owner: ChatOwner) -> Option<ChatSession> {
        registry.sessions.lock().unwrap().insert(
            id.into(),
            owner,
            spawn("sleep 60", Arc::default(), Arc::default()),
        )
    }

    fn live(registry: &ChatRegistry, id: &str) -> bool {
        registry
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|session| session.status().is_live())
    }

    #[test]
    fn registry_closes_every_agent_of_a_task_only() {
        let registry = ChatRegistry::default();
        for (id, task, agent) in [
            ("a", "t1", "codex"),
            ("b", "t1", "claude"),
            ("c", "t2", "codex"),
        ] {
            register(&registry, id, owner(task, agent, ChatOrigin::User));
        }
        register(
            &registry,
            "run",
            owner("t1", "codex", ChatOrigin::Automation),
        );
        let removed = registry.remove_task("t1");
        assert_eq!(removed.len(), 3);
        for session in removed {
            session.terminate();
        }
        assert!(registry
            .with_session("t2", "codex", |s| Ok(s.status().is_live()))
            .unwrap());
        registry.shutdown_all();
        assert!(registry.sessions.lock().unwrap().0.is_empty());
    }

    #[test]
    fn each_chat_tab_of_an_agent_has_its_own_primary() {
        let registry = ChatRegistry::default();
        register(&registry, "main", owner("t1", "claude", ChatOrigin::User));
        register(
            &registry,
            "second",
            ChatOwner::user("t1", "claude", Some("a1")),
        );
        assert!(live(&registry, "main") && live(&registry, "second"));
        let primary_of = |slot: &str| {
            registry
                .sessions
                .lock()
                .unwrap()
                .primary("t1", slot)
                .map(|(id, _)| id.clone())
        };
        assert_eq!(primary_of("claude").as_deref(), Some("main"));
        assert_eq!(primary_of("claude@a1").as_deref(), Some("second"));

        let replaced = register(
            &registry,
            "third",
            ChatOwner::user("t1", "claude", Some("a1")),
        )
        .unwrap();
        replaced.terminate();
        assert_eq!(primary_of("claude@a1").as_deref(), Some("third"));
        assert_eq!(primary_of("claude").as_deref(), Some("main"));
        registry.shutdown_all();
    }

    #[test]
    fn a_user_session_in_the_main_tab_keeps_the_legacy_slot() {
        let main = ChatOwner::user("t1", "codex", Some(tabs::MAIN_TAB));
        assert_eq!(main.tab, None);
        assert_eq!(main.conversation_slot("pane"), "codex");
        let tab = ChatOwner::user("t1", "codex", Some("a1"));
        assert_eq!(tab.conversation_slot("pane"), "codex@a1");
        assert_eq!(
            serde_json::to_value(&tab).unwrap()["tab"],
            serde_json::json!("a1")
        );
    }

    #[test]
    fn live_user_sessions_with_a_conversation_are_the_ones_interrupted() {
        let registry = ChatRegistry::default();
        for (agent, conversation) in [
            ("claude", Some("c1")),
            ("codex", None),
            ("opencode", Some("c3")),
        ] {
            insert_live_session(&registry, "t1", agent, conversation);
        }
        register(
            &registry,
            "run",
            owner("t1", "claude", ChatOrigin::Automation),
        );
        let sessions = registry.sessions.lock().unwrap();
        let automation = &sessions.get("run").unwrap().shared;
        automation
            .lock()
            .unwrap()
            .turns
            .change_conversation("c9".into());
        drop(sessions);
        registry
            .with_session("t1", "opencode", |s| {
                s.terminate();
                Ok(())
            })
            .unwrap();

        assert_eq!(
            registry.live_conversations(),
            vec![interrupted::InterruptedSession {
                task_id: "t1".into(),
                agent: "claude".into(),
                tab: None,
                conversation_id: "c1".into(),
            }]
        );
        registry.shutdown_all();
    }

    #[test]
    fn only_starting_or_busy_sessions_have_a_turn_in_progress() {
        let registry = ChatRegistry::default();
        assert!(!registry.has_turn_in_progress());
        insert_live_session(&registry, "t1", "claude", None);
        assert!(!registry.has_turn_in_progress());
        set_turn(&registry, "t1", "claude", true);
        assert!(registry.has_turn_in_progress());
        registry
            .with_session("t1", "claude", |session| {
                session.shared.lock().unwrap().snapshot.status = ChatStatus::Starting;
                Ok(())
            })
            .unwrap();
        assert!(registry.has_turn_in_progress());
        registry.shutdown_all();
        assert!(!registry.has_turn_in_progress());
    }

    #[test]
    fn stopping_one_agent_keeps_the_others_and_reports_the_exit() {
        let registry = ChatRegistry::default();
        let statuses = Arc::new(Mutex::new(Vec::new()));
        for agent in ["codex", "claude"] {
            registry.sessions.lock().unwrap().insert(
                agent.into(),
                owner("t1", agent, ChatOrigin::User),
                spawn("sleep 60", Arc::default(), statuses.clone()),
            );
        }
        registry.remove("t1", "codex").unwrap().stop();
        assert!(registry.remove("t1", "codex").is_none());
        assert_eq!(
            statuses.lock().unwrap().last(),
            Some(&ChatStatus::Exited { code: None })
        );
        assert!(registry
            .with_session("t1", "claude", |s| Ok(s.status().is_live()))
            .unwrap());
        registry.shutdown_all();
    }

    #[test]
    fn a_task_agent_runs_an_automation_beside_its_primary_session() {
        let registry = ChatRegistry::default();
        assert!(register(
            &registry,
            "run",
            owner("t1", "codex", ChatOrigin::Automation)
        )
        .is_none());
        assert!(register(&registry, "pane", owner("t1", "codex", ChatOrigin::User)).is_none());
        let primary = registry
            .sessions
            .lock()
            .unwrap()
            .primary("t1", "codex")
            .map(|(id, _)| id.clone());
        assert_eq!(primary.as_deref(), Some("pane"));

        let mut infos = registry.sessions.lock().unwrap().list();
        infos.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        let described: Vec<_> = infos
            .iter()
            .map(|info| (info.session_id.as_str(), info.owner.origin))
            .collect();
        assert_eq!(
            described,
            [("pane", ChatOrigin::User), ("run", ChatOrigin::Automation)]
        );
        let json = serde_json::to_value(&infos[1]).unwrap();
        assert_eq!(json["sessionId"], "run");
        assert_eq!(json["origin"], "automation");
        assert_eq!(json["taskId"], "t1");

        let replaced = register(
            &registry,
            "restarted",
            owner("t1", "codex", ChatOrigin::User),
        );
        replaced.unwrap().terminate();
        assert!(live(&registry, "run"));
        assert!(live(&registry, "restarted"));
        registry.shutdown_all();
    }

    #[test]
    fn detaching_or_stopping_the_primary_leaves_the_automation_running() {
        let registry = ChatRegistry::default();
        register(&registry, "pane", owner("t1", "codex", ChatOrigin::User));
        register(
            &registry,
            "run",
            owner("t1", "codex", ChatOrigin::Automation),
        );
        let (pane_sink, run_sink) = (Channel::new(|_| Ok(())), Channel::new(|_| Ok(())));
        {
            let sessions = registry.sessions.lock().unwrap();
            sessions.get("pane").unwrap().attach(pane_sink);
            sessions.get("run").unwrap().attach(run_sink);
        }
        registry
            .with_session("t1", "codex", |session| {
                session.detach(7);
                Ok(())
            })
            .unwrap();
        let attached = |id: &str| {
            let sessions = registry.sessions.lock().unwrap();
            let attached = sessions
                .get(id)
                .unwrap()
                .shared
                .lock()
                .unwrap()
                .sink
                .is_attached();
            attached
        };
        assert!(!attached("pane"));
        assert!(attached("run"));

        registry.remove("t1", "codex").unwrap().stop();
        assert!(registry.remove("t1", "codex").is_none());
        assert!(live(&registry, "run"));
        assert!(attached("run"));
        registry.shutdown_all();
    }

    impl PrimaryClaim {
        fn into_replacement(self) -> Option<(String, Option<ChatSession>)> {
            let PrimaryClaim::Replace { session_id, stale } = self else {
                return None;
            };
            Some((session_id, stale))
        }
    }

    fn sink_attached(registry: &ChatRegistry, id: &str) -> bool {
        let sessions = registry.sessions.lock().unwrap();
        let attached = sessions
            .get(id)
            .unwrap()
            .shared
            .lock()
            .unwrap()
            .sink
            .is_attached();
        attached
    }

    fn generation(registry: &ChatRegistry, id: &str) -> u64 {
        let sessions = registry.sessions.lock().unwrap();
        let generation = sessions
            .get(id)
            .unwrap()
            .shared
            .lock()
            .unwrap()
            .snapshot
            .generation;
        generation
    }

    #[test]
    fn opening_attaches_to_the_live_primary_or_replaces_it_keeping_its_id() {
        let registry = ChatRegistry::default();
        let claim = |mode| {
            registry
                .sessions
                .lock()
                .unwrap()
                .claim_primary("t1", "codex", mode)
        };
        let (session_id, stale) = claim(OpenMode::Attach).into_replacement().unwrap();
        assert!(uuid::Uuid::parse_str(&session_id).is_ok());
        assert!(stale.is_none());

        register(&registry, "pane", owner("t1", "codex", ChatOrigin::User));
        register(
            &registry,
            "run",
            owner("t1", "codex", ChatOrigin::Automation),
        );
        assert!(matches!(
            claim(OpenMode::Attach),
            PrimaryClaim::Open { session_id, .. } if session_id == "pane"
        ));
        assert!(claim(OpenMode::Attach).into_replacement().is_none());

        let (session_id, stale) = claim(OpenMode::Restart).into_replacement().unwrap();
        assert_eq!(session_id, "pane");
        stale.unwrap().terminate();
        assert!(registry.sessions.lock().unwrap().get("pane").is_none());
        assert!(live(&registry, "run"));
        registry.shutdown_all();
    }

    fn start_turn(registry: &ChatRegistry, task_id: &str) {
        registry
            .with_session(task_id, "codex", |session| {
                session.with_provider(|_, _, out| {
                    out.starts_turn = true;
                    Ok(())
                })
            })
            .unwrap();
    }

    #[test]
    fn a_starting_turn_reads_busy_while_its_checkpoint_is_captured() {
        let registry = ChatRegistry::default();
        insert_live_session(&registry, "t1", "codex", None);
        start_turn(&registry, "t1");
        let session = registry.primary_session("t1", "codex").unwrap();
        let _capturing = session.shared.lock().unwrap();

        assert_eq!(session.status(), ChatStatus::Busy);
        assert!(registry.has_turn_in_progress());
    }

    #[test]
    fn a_session_held_by_a_slow_action_blocks_no_other_task() {
        let registry = Arc::new(ChatRegistry::default());
        insert_live_session(&registry, "busy", "codex", None);
        insert_live_session(&registry, "other", "codex", None);
        start_turn(&registry, "busy");
        let busy = registry
            .with_session("busy", "codex", |session| Ok(session.shared.clone()))
            .unwrap();
        let capturing = busy.lock().unwrap();

        let (done, finished) = std::sync::mpsc::channel();
        let other_tasks = registry.clone();
        thread::spawn(move || {
            let chats = other_tasks.sessions.lock().unwrap().list();
            let generation = other_tasks
                .with_session("other", "codex", |session| {
                    let opened = session.attach(Channel::new(|_| Ok(())));
                    session.detach(opened.generation);
                    Ok(opened.generation)
                })
                .unwrap();
            let in_progress = other_tasks.has_turn_in_progress();
            done.send((chats, generation, in_progress)).unwrap();
        });
        let (chats, generation, in_progress) = finished
            .recv_timeout(Duration::from_secs(30))
            .expect("other tasks waited for the busy session");
        drop(capturing);

        let busy_status = chats
            .iter()
            .find(|chat| chat.owner.task_id == "busy")
            .map(|chat| chat.activity.status.clone());
        assert_eq!(busy_status, Some(ChatStatus::Busy));
        assert_eq!(generation, 7);
        assert!(in_progress);
        registry.shutdown_all();
    }

    #[test]
    fn detach_targets_the_given_session_or_the_primary() {
        let registry = ChatRegistry::default();
        register(&registry, "pane", owner("t1", "codex", ChatOrigin::User));
        register(
            &registry,
            "run",
            owner("t1", "codex", ChatOrigin::Automation),
        );
        {
            let sessions = registry.sessions.lock().unwrap();
            sessions
                .get("pane")
                .unwrap()
                .attach(Channel::new(|_| Ok(())));
            sessions
                .get("run")
                .unwrap()
                .attach(Channel::new(|_| Ok(())));
        }
        let detach = |generation, session_id: Option<&str>| {
            let session = registry
                .sessions
                .lock()
                .unwrap()
                .attached("t1", "codex", session_id);
            if let Some(session) = session {
                session.detach(generation);
            }
        };

        detach(generation(&registry, "run"), Some("run"));
        assert!(!sink_attached(&registry, "run"));
        assert!(sink_attached(&registry, "pane"));

        detach(generation(&registry, "pane") + 1, None);
        assert!(sink_attached(&registry, "pane"));
        detach(generation(&registry, "pane"), None);
        assert!(!sink_attached(&registry, "pane"));
        detach(0, Some("missing"));
        registry.shutdown_all();
    }

    #[test]
    fn automation_conversations_never_take_the_primary_slot() {
        let user = owner("t1", "codex", ChatOrigin::User);
        let automation = owner("t1", "codex", ChatOrigin::Automation);
        assert_eq!(user.conversation_slot("pane"), "codex");
        assert_eq!(automation.conversation_slot("run"), "codex#run");
    }

    #[test]
    fn opens_are_serialized_per_task_agent_only() {
        let registry = ChatRegistry::default();
        let key = ("t1".to_string(), "claude".to_string());
        let first = registry.open_lock(&key);
        let held = first.try_lock().unwrap();
        assert!(registry.open_lock(&key).try_lock().is_err());
        assert!(registry
            .open_lock(&("t1".to_string(), "codex".to_string()))
            .try_lock()
            .is_ok());
        drop(held);
        assert!(registry.open_lock(&key).try_lock().is_ok());
    }

    #[test]
    fn file_search_and_dropped_image_commands_read_from_disk() {
        let dir = std::env::temp_dir().join(format!("wtm-chat-commands-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let shot = dir.join("shot.png");
        std::fs::write(&shot, "hi").unwrap();

        let found = tauri::async_runtime::block_on(chat_file_search(
            Vec::new(),
            format!("{}/sh", dir.display()),
        ))
        .unwrap();
        assert_eq!(found[0].name, "shot.png");
        let image =
            tauri::async_runtime::block_on(chat_read_image(shot.display().to_string())).unwrap();
        assert_eq!(image.data, "aGk=");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clipboard_text_is_read_natively_only_on_macos() {
        let read = tauri::async_runtime::block_on(chat_clipboard_text());
        assert_eq!(read.is_ok(), cfg!(target_os = "macos"));
    }

    #[test]
    fn a_conversation_has_messages_once_someone_writes_beyond_what_it_carries() {
        let message = ChatItem::new("u1", ItemKind::User, "hello");
        let carried = ChatItem {
            origin: Some("codex".into()),
            ..message.clone()
        };
        assert!(!has_messages(std::slice::from_ref(&carried)));
        assert!(has_messages(&[carried, message]));
    }

    #[test]
    fn only_sessions_of_a_task_remember_their_conversation() {
        let dir = std::env::temp_dir().join(format!("wtm-chat-remember-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let folders = [dir.display().to_string()];
        let remembered = |task: &str| {
            let owner = owner(task, "claude", ChatOrigin::Automation);
            let target = SessionTarget::new("s1".into(), owner, &folders).unwrap();
            remember_conversation(&dir, &target, None)(KeptConversation {
                id: "c1".into(),
                written: false,
            });
            let cwd = target.cwd().to_string();
            ConversationStore::new(&dir).get(task, "claude#s1", &cwd)
        };

        assert_eq!(remembered(""), None);
        assert_eq!(remembered("t1").as_deref(), Some("c1"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
