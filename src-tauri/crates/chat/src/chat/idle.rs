//! Suspends a chat whose agent idles: its process stops and frees its memory while the session
//! keeps the conversation, so the pane shows it as before. The next message runs the agent again
//! on the same conversation, model, effort and permission mode. The time is the
//! `suspendIdleChatsAfterMinutes` preference, an hour unless set and never when `null`.

use std::sync::{Arc, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_store::StoreExt;

use super::headless::{START_POLL, START_WAIT};
use super::model::{ChatEvent, ChatSetting, ChatStatus, ProviderOutput, QUEUED};
use super::preferences::ModelSelection;
use super::{
    blocking, conversation_store, has_messages, idle_compaction, peer_dirs, prepare_launch,
    session_setup, start_session, ChatOwner, ChatRegistry, ChatSession, SessionTarget, Shared,
    SETTING_WAIT,
};
use crate::agents::permission::PermissionPolicy;
use crate::agents::{Agents, ChatRequest};

const PREFERENCES_STORE: &str = "store.json";
const SUSPEND_AFTER_KEY: &str = "suspendIdleChatsAfterMinutes";
const DEFAULT_SUSPEND_AFTER: Duration = Duration::from_secs(60 * 60);
const CLOSED_MEANWHILE: &str = "The chat was closed or changed while its agent started again";
const MODE_NOT_RESTORED: &str =
    "The agent started again with other permissions; choose the ones to use and send the message again";

/// What to do with a session while it idles, read each time so a change applies at once.
#[derive(Clone)]
pub(super) struct IdlePolicy {
    pub compacts: idle_compaction::Enabled,
    pub suspends_after: Arc<dyn Fn() -> Option<Duration> + Send + Sync>,
}

impl IdlePolicy {
    pub fn of<R: Runtime>(app: &AppHandle<R>) -> Self {
        let compacts = idle_compaction::enabled_by(app);
        let app = app.clone();
        Self {
            compacts,
            suspends_after: Arc::new(move || {
                suspend_after(
                    app.get_store(PREFERENCES_STORE)
                        .and_then(|store| store.get(SUSPEND_AFTER_KEY)),
                )
            }),
        }
    }
}

fn suspend_after(stored: Option<Value>) -> Option<Duration> {
    match stored {
        Some(Value::Null) => None,
        stored => Some(
            stored
                .and_then(|minutes| minutes.as_u64())
                .filter(|minutes| *minutes > 0)
                .map_or(DEFAULT_SUSPEND_AFTER, |minutes| {
                    Duration::from_secs(minutes.saturating_mul(60))
                }),
        ),
    }
}

/// Compacts and suspends the session as it idles, until its agent stops.
pub(super) fn watch(session: &ChatSession, policy: &IdlePolicy, interval: Duration) {
    loop {
        thread::sleep(interval);
        let compacts = (policy.compacts)();
        let suspends_after = (policy.suspends_after)();
        let now = SystemTime::now();
        let mut state = session.shared.lock().unwrap();
        if !state.snapshot.status.is_live() {
            return;
        }
        if state.history_busy {
            continue;
        }
        if compacts {
            state.compact_if_idle(now, &*session.remember, &session.notify);
        }
        if suspends_after.is_some_and(|after| state.may_suspend(now, after, compacts)) {
            session.suspend(state);
            return;
        }
    }
}

impl Shared {
    /// Nothing runs, waits or would be lost with the agent's process, and nobody used the chat for
    /// `after`.
    fn may_suspend(&self, now: SystemTime, after: Duration, compacts: bool) -> bool {
        let snapshot = &self.snapshot;
        let idle_for = now.duration_since(self.last_used).unwrap_or_default();
        let resumable = self.turns.conversation().is_some() && !self.resuming();
        let at_rest = snapshot.status == ChatStatus::Idle
            && !self.waiting()
            && !self.history_busy
            && !snapshot.background_agents
            && !snapshot.background_work;
        idle_for >= after
            && resumable
            && at_rest
            && !self.turns.turn_open()
            && !self.provider.configuring()
            && !self.provider.works_between_turns(now)
            && !self.holds_unsent_input()
            && !self.signing_in_to_mcp()
            && !(compacts && self.compaction_ahead(now))
    }

    /// A queued message, a command's output for the next one or the digest of the conversation
    /// this one continues, which only the running agent has.
    fn holds_unsent_input(&self) -> bool {
        let queued = |status: &Option<String>| status.as_deref() == Some(QUEUED);
        !self.shells.is_empty()
            || !self.shell_context.is_empty()
            || (self.handoff.is_some() && self.written != Some(true))
            || self.snapshot.items.iter().any(|item| queued(&item.status))
    }

    fn signing_in_to_mcp(&self) -> bool {
        let mcp = self.snapshot.controls.mcp.as_ref();
        mcp.is_some_and(|mcp| mcp.sign_in.is_some())
    }

    /// The idle compaction makes resuming cheaper, so it goes first while its time is still to come.
    fn compaction_ahead(&self, now: SystemTime) -> bool {
        let (Some(since), Some(ttl)) = (self.idle_since, self.provider.prompt_cache_ttl()) else {
            return false;
        };
        let idle_for = now.duration_since(since).unwrap_or_default();
        !self.idle_compacting
            && idle_for < ttl
            && idle_compaction::is_large(self.snapshot.controls.context)
    }

    pub(super) fn resuming(&self) -> bool {
        self.resuming.is_some()
    }
}

/// What a resumed session has yet to take back before it takes messages.
pub(super) struct Resuming {
    pub mode: Option<String>,
}

impl ChatSession {
    /// Holds the process while it stops, so resuming the conversation waits for it.
    fn suspend(&self, mut state: MutexGuard<Shared>) {
        let mut process = self.process.lock().unwrap();
        let mut out = ProviderOutput::default();
        state.provider.shutdown("chat suspended", &mut out);
        out.status(ChatStatus::Suspended);
        state.commit(out, &*self.remember, &self.notify);
        state.stdin = None;
        drop(state);
        if let Some(mut process) = process.take() {
            process.terminate();
        }
    }

    pub(super) fn wait_stopped(&self) {
        drop(self.process.lock().unwrap());
    }

    /// The id a message of a suspended chat has once its agent replays the conversation.
    pub(super) fn replayed_id(&self, item_id: String) -> String {
        let state = self.shared.lock().unwrap();
        let suspended = state.snapshot.status == ChatStatus::Suspended;
        let replayed = suspended.then(|| state.provider.agent_message_id(&item_id));
        replayed.flatten().unwrap_or(item_id)
    }

    /// Counts as use of a chat that needs no waking; `false` when it does.
    fn use_awake(&self) -> bool {
        let mut state = self.shared.lock().unwrap();
        state.last_used = SystemTime::now();
        state.snapshot.status != ChatStatus::Suspended && !state.resuming()
    }

    /// Takes the pane and the conversation it shows from the suspended session. An agent that
    /// replays its history later keeps showing the earlier items until then.
    fn take_over(&self, suspended: &ChatSession) {
        let mut earlier = suspended.shared.lock().unwrap();
        let mut state = self.shared.lock().unwrap();
        let wake = state.sink.wake.clone();
        state.sink = std::mem::take(&mut earlier.sink);
        state.sink.wake = wake;
        state.resuming = Some(Resuming {
            mode: earlier.snapshot.controls.mode.clone(),
        });
        let replayed = state
            .snapshot
            .items
            .iter()
            .any(|item| item.origin.is_none());
        if replayed {
            let items = state.snapshot.items.clone();
            state.show(ChatEvent::Items { items });
        } else {
            state.snapshot.items = std::mem::take(&mut earlier.snapshot.items);
        }
        let status = state.snapshot.status.clone();
        state.show(ChatEvent::Status { status });
    }

    /// Waits for the resumed agent to take messages in the permission mode it was suspended in.
    fn settle(&self, deadline: Instant) -> Result<(), String> {
        let shown_mode = |state: &Shared| state.snapshot.controls.mode.clone();
        let wanted = {
            let state = self.shared.lock().unwrap();
            state.resuming.as_ref().and_then(|left| left.mode.clone())
        };
        loop {
            let state = self.shared.lock().unwrap();
            match &state.snapshot.status {
                ChatStatus::Failed { message } => return Err(message.clone()),
                status if !status.is_live() => return Err(CLOSED_MEANWHILE.into()),
                ChatStatus::Starting => {}
                _ if wanted.is_none() || shown_mode(&state).is_some() => break,
                _ => {}
            }
            drop(state);
            if Instant::now() >= deadline {
                return Err("The agent did not start again in time".into());
            }
            thread::sleep(START_POLL);
        }
        wanted.map_or(Ok(()), |mode| self.restore_mode(mode))?;
        self.shared.lock().unwrap().resuming = None;
        Ok(())
    }

    /// The user's choice replaces the mode a chat that has yet to resume goes back to.
    pub(super) fn resume_in_mode(&self, mode: &str) {
        let mut state = self.shared.lock().unwrap();
        if state.snapshot.status == ChatStatus::Suspended {
            state.snapshot.controls.mode = Some(mode.into());
        }
        if let Some(resuming) = &mut state.resuming {
            resuming.mode = Some(mode.into());
        }
    }

    fn restore_mode(&self, mode: String) -> Result<(), String> {
        let current = || self.shared.lock().unwrap().snapshot.controls.mode.clone();
        if current().as_ref() == Some(&mode) {
            return Ok(());
        }
        let setting = ChatSetting::Mode(mode.clone());
        self.with_provider(|provider, _, out| provider.configure(&setting, out))
            .and_then(|()| self.wait_configured(Instant::now() + SETTING_WAIT))
            .map_err(|error| format!("{MODE_NOT_RESTORED} ({error})"))?;
        (current() == Some(mode))
            .then_some(())
            .ok_or_else(|| MODE_NOT_RESTORED.into())
    }
}

impl Shared {
    fn show(&mut self, event: ChatEvent) {
        self.sink.push(event, &self.snapshot, Instant::now());
    }
}

impl ChatRegistry {
    /// Runs the agent of the slot's chat again when it was suspended, before an action that needs
    /// it. Blocks until it takes messages, holding the slot's open lock.
    pub(super) fn wake<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        task_id: &str,
        slot: &str,
    ) -> Result<(), String> {
        let awake = self
            .primary_session(task_id, slot)
            .map_or(true, |session| session.use_awake());
        if awake {
            return Ok(());
        }
        let open_lock = self.open_lock(&(task_id.to_string(), slot.to_string()));
        let _opening = open_lock.blocking_lock();
        self.wake_locked(app, task_id, slot)
    }

    /// [`Self::wake`] for a caller that holds the slot's open lock.
    pub(super) fn wake_locked<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        task_id: &str,
        slot: &str,
    ) -> Result<(), String> {
        let Some(session) = self.primary_session(task_id, slot) else {
            return Ok(());
        };
        if session.use_awake() {
            return Ok(());
        }
        let session = if session.status() == ChatStatus::Suspended {
            self.relaunch(app, &session)?
        } else {
            session
        };
        session.settle(Instant::now() + START_WAIT)
    }

    /// Replaces the suspended session with one running its agent, under the same id and generation
    /// so the pane goes on with it.
    fn relaunch<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        suspended: &ChatSession,
    ) -> Result<ChatSession, String> {
        let entry = self.sessions.lock().unwrap().entry_of(suspended);
        let (session_id, owner) = entry.ok_or(CLOSED_MEANWHILE)?;
        suspended.wait_stopped();
        let session = resume(app, self, session_id.clone(), owner.clone(), suspended)?;
        let mut sessions = self.sessions.lock().unwrap();
        let kept = sessions.entry_of(suspended).is_some();
        if !kept || suspended.shared.lock().unwrap().history_busy {
            drop(sessions);
            session.stop();
            if kept {
                (suspended.notify)(suspended.shared.lock().unwrap().activity());
            }
            return Err(CLOSED_MEANWHILE.into());
        }
        session.take_over(suspended);
        sessions.insert(session_id, owner, session.clone());
        Ok(session)
    }
}

/// [`ChatRegistry::wake`] from async code.
pub(super) async fn wake<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    slot: String,
) -> Result<(), String> {
    blocking(move || app.state::<ChatRegistry>().wake(&app, &task_id, &slot)).await
}

/// Starts the agent on the conversation the suspended session keeps.
fn resume<R: Runtime>(
    app: &AppHandle<R>,
    registry: &ChatRegistry,
    session_id: String,
    owner: ChatOwner,
    suspended: &ChatSession,
) -> Result<ChatSession, String> {
    let adapter = Agents::of(app).get(&owner.agent)?;
    let (generation, folders, conversation, written, selection) = {
        let state = suspended.shared.lock().unwrap();
        let controls = &state.snapshot.controls;
        (
            state.snapshot.generation,
            state.turns.folders().to_vec(),
            state.turns.conversation().map(String::from),
            state.written == Some(true) || has_messages(&state.snapshot.items),
            ModelSelection {
                model: controls.model.clone(),
                effort: controls.effort.clone(),
            },
        )
    };
    let slot = owner.conversation_slot(&session_id);
    let target = SessionTarget::new(session_id, owner, &folders)?;
    let fork = conversation_store(app)?
        .entry(&target.owner.task_id, &slot, target.cwd())
        .filter(|entry| Some(&entry.conversation_id) == conversation.as_ref())
        .and_then(|entry| entry.fork);
    let request = ChatRequest {
        cwd: target.cwd().to_string(),
        extra_dirs: peer_dirs(&target.folders),
        resume: conversation.clone(),
        pinned: written,
        fork,
        handoff: None,
        permission: PermissionPolicy::Interactive,
        output_schema: None,
        name: None,
    };
    let (mut launch, handoff) =
        prepare_launch(app, adapter.as_ref(), &target.owner, request, None)?;
    if !selection.is_empty() {
        launch.provider.restore_selection(selection);
    }
    let handoff_link = handoff.as_ref().map(|handoff| handoff.link.clone());
    let mut setup = session_setup(app, registry, &target, None, handoff_link, conversation)?;
    setup.generation = generation;
    start_session(&target.owner, launch, handoff, setup)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::handoff::{Handoff, HandoffLink};
    use super::super::model::{
        ChatControls, ChatItem, ContextUsage, DetailFormat, ItemKind, McpControls, McpSignIn,
        PendingKind, PendingRequest,
    };
    use super::super::tests::{idle_after_turn, silent, spawn};
    use super::*;

    const HOUR: Duration = DEFAULT_SUSPEND_AFTER;
    const MINUTE: Duration = Duration::from_secs(60);

    fn idle_chat(context_tokens: u64) -> Shared {
        let (mut shared, _) = idle_after_turn(context_tokens);
        shared.turns.change_conversation("conv".into());
        shared
    }

    fn suspends_after(shared: &Shared, idle_for: Duration, after: Duration) -> bool {
        shared.may_suspend(shared.last_used + idle_for, after, true)
    }

    fn assert_keeps_on(change: impl FnOnce(&mut Shared)) {
        let mut shared = idle_chat(10_000);
        assert!(suspends_after(&shared, HOUR, HOUR));
        change(&mut shared);
        assert!(!suspends_after(&shared, HOUR, HOUR));
    }

    #[test]
    fn the_time_is_an_hour_unless_set_and_null_turns_it_off() {
        assert_eq!(suspend_after(None), Some(HOUR));
        assert_eq!(suspend_after(Some(json!(0))), Some(HOUR));
        assert_eq!(suspend_after(Some(json!("5"))), Some(HOUR));
        assert_eq!(suspend_after(Some(json!(5))), Some(5 * MINUTE));
        assert_eq!(suspend_after(Some(Value::Null)), None);
    }

    #[test]
    fn a_chat_is_suspended_once_idle_for_the_whole_time() {
        let shared = idle_chat(10_000);
        assert!(!suspends_after(&shared, 59 * MINUTE, HOUR));
        assert!(suspends_after(&shared, 60 * MINUTE, HOUR));
    }

    #[test]
    fn a_chat_that_works_or_waits_for_the_user_keeps_its_agent() {
        assert_keeps_on(|chat| chat.snapshot.status = ChatStatus::Busy);
        assert_keeps_on(|chat| chat.snapshot.status = ChatStatus::Starting);
        assert_keeps_on(|chat| chat.snapshot.background_agents = true);
        assert_keeps_on(|chat| chat.snapshot.background_work = true);
        assert_keeps_on(|chat| chat.history_busy = true);
        assert_keeps_on(|chat| chat.resuming = Some(Resuming { mode: None }));
        assert_keeps_on(|chat| {
            chat.snapshot.pending.push(PendingRequest {
                id: "1".into(),
                title: "Run".into(),
                detail: None,
                format: DetailFormat::Text,
                kind: PendingKind::Unsupported,
            })
        });
        assert_keeps_on(|chat| {
            chat.snapshot.controls.mcp = Some(Box::new(McpControls {
                sign_in: Some(McpSignIn {
                    server: "docs".into(),
                    url: "https://example.com".into(),
                }),
                ..Default::default()
            }))
        });
    }

    #[test]
    fn a_chat_holding_what_only_its_agent_has_keeps_it() {
        assert_keeps_on(|chat| chat.turns = Default::default());
        assert_keeps_on(|chat| chat.shell_context.push("ls".into()));
        assert_keeps_on(|chat| {
            let queued = ChatItem::new("u2", ItemKind::User, "next").with_status(QUEUED);
            chat.snapshot.items.push(queued)
        });
        let continued = Handoff {
            link: HandoffLink {
                agent: "codex".into(),
                conversation_id: "earlier".into(),
            },
            carried: Vec::new(),
            digest: "What was said before".into(),
        };
        assert_keeps_on(|chat| chat.handoff = Some(continued.clone()));
        let mut read = idle_chat(10_000);
        read.handoff = Some(continued);
        read.written = Some(true);
        assert!(suspends_after(&read, HOUR, HOUR));
    }

    #[test]
    fn an_idle_compaction_still_to_come_goes_before_suspending() {
        let mut large = idle_chat(250_000);
        assert!(!suspends_after(&large, 30 * MINUTE, 30 * MINUTE));
        assert!(large.may_suspend(large.last_used + 30 * MINUTE, 30 * MINUTE, false));
        assert!(suspends_after(&large, 61 * MINUTE, 30 * MINUTE));

        let mut compacted = idle_chat(250_000);
        compacted.idle_since = None;
        assert!(suspends_after(&compacted, 30 * MINUTE, 30 * MINUTE));

        let last_used = large.last_used;
        large.compact_if_idle(last_used + 56 * MINUTE, &drop, &silent());
        assert_eq!(large.snapshot.status, ChatStatus::Busy);
        let ended = ProviderOutput {
            completes_turn: true,
            ..Default::default()
        };
        large.commit(ended, &drop, &silent());
        large.snapshot.status = ChatStatus::Idle;
        assert_eq!(
            large.last_used, last_used,
            "compacting is not using the chat"
        );
        assert!(suspends_after(&large, 57 * MINUTE, 30 * MINUTE));
    }

    /// A session whose agent has yet to take back its mode.
    fn resuming(status: ChatStatus) -> ChatSession {
        let session = spawn("cat", Arc::default(), Arc::default());
        {
            let mut state = session.shared.lock().unwrap();
            state.snapshot.status = status;
            state.resuming = Some(Resuming {
                mode: Some("plan".into()),
            });
        }
        session
    }

    #[test]
    fn a_session_that_does_not_come_back_in_time_or_ends_takes_no_message() {
        let settled = |status| {
            let session = resuming(status);
            let settled = session.settle(Instant::now()).unwrap_err();
            assert!(!session.use_awake());
            session.terminate();
            settled
        };
        assert!(settled(ChatStatus::Starting).contains("in time"));
        assert!(settled(ChatStatus::Idle).contains("in time"));
        assert_eq!(settled(ChatStatus::Exited { code: None }), CLOSED_MEANWHILE);
        let message = "The model is gone".to_string();
        assert_eq!(
            settled(ChatStatus::Failed {
                message: message.clone()
            }),
            message
        );
    }

    #[test]
    fn an_agent_that_does_not_adopt_the_mode_waits_for_the_user_to_choose_one() {
        let session = resuming(ChatStatus::Idle);
        session.shared.lock().unwrap().snapshot.controls = ChatControls {
            mode: Some("default".into()),
            context: Some(ContextUsage { used: 1, max: 2 }),
            ..Default::default()
        };
        let settled = session.settle(Instant::now() + HOUR);
        assert_eq!(settled, Err(MODE_NOT_RESTORED.into()));
        assert!(!session.use_awake());

        session.resume_in_mode("default");
        assert_eq!(session.settle(Instant::now() + HOUR), Ok(()));
        assert!(session.use_awake());
        session.terminate();
    }
}
