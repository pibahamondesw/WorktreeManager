//! Sessions an automation starts from Rust with no pane attached. They run beside the task
//! agent's primary session under the policy they are given, broadcast `chat-status` like any other
//! session and remember their conversation in their own slot; a pane can attach later by id.
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tauri::{AppHandle, Runtime};

use super::conversations::ConversationFork;
use super::model::{ChatImage, ChatSetting, ChatSnapshot, ChatStatus, ItemKind, PendingKind};
use super::preferences::ModelSelection;
use super::{
    prepare_launch, session_setup, start_session, ChatOrigin, ChatOwner, ChatRegistry, ChatSession,
    SessionTarget,
};
use crate::agents::permission::{PendingDefault, PermissionPolicy};
use crate::agents::{Agents, ChatRequest};
use wtm_base::agent_session::{AgentBlock, SettledRequest, TurnEnd};

const TURN_STOPPED: &str = "The turn was stopped before it finished";
const TURN_POLL: Duration = Duration::from_millis(250);
pub(super) const START_WAIT: Duration = Duration::from_secs(60);
pub(super) const START_POLL: Duration = Duration::from_millis(50);

/// Where a headless session runs, the conversation it continues if it is not a new one, the
/// schema its final replies follow, the environment its agent process starts with, the name of a
/// new conversation and the model and effort it must run with.
pub struct HeadlessRequest {
    pub folders: Vec<String>,
    pub resume: Option<String>,
    /// The fork `resume` names, when it is one the agent has not written yet.
    pub fork: Option<ConversationFork>,
    pub output_schema: Option<Value>,
    pub env: Vec<(String, String)>,
    pub name: Option<String>,
    pub selection: ModelSelection,
}

impl ChatRegistry {
    /// Blocks while the agent launches; returns the id the session is driven and attached by.
    pub fn start_headless<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        task_id: &str,
        agent: &str,
        request: HeadlessRequest,
        policy: PermissionPolicy,
    ) -> Result<String, String> {
        self.start_automation(app, task_id, agent, None, request, policy)
    }

    /// Starts an automation session keeping its conversation in `tab` of the task, if any.
    pub(super) fn start_automation<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        task_id: &str,
        agent: &str,
        tab: Option<String>,
        request: HeadlessRequest,
        policy: PermissionPolicy,
    ) -> Result<String, String> {
        let owner = ChatOwner {
            task_id: task_id.to_string(),
            agent: agent.to_string(),
            tab,
            origin: ChatOrigin::Automation,
        };
        self.start_unattached(app, owner, request, policy)
    }

    /// Waits for the agent to leave `Starting`: Codex takes turns only once its thread exists.
    pub(super) fn wait_started(&self, session_id: &str, deadline: Instant) -> Result<(), String> {
        self.wait_for(session_id, deadline, |session| {
            let status = session.status();
            (status.is_live() && status != ChatStatus::Starting).then_some(())
        })
    }

    /// Lets the agent start, so its conversation is known before the first turn, which tells how a
    /// start that failed ended.
    pub fn settle_start(&self, session_id: &str) {
        let _ = self.wait_started(session_id, Instant::now() + START_WAIT);
    }

    /// Polls the session until `ready` yields, failing once it ends or `deadline` passes.
    pub(super) fn wait_for<T>(
        &self,
        session_id: &str,
        deadline: Instant,
        ready: impl Fn(&ChatSession) -> Option<T>,
    ) -> Result<T, String> {
        loop {
            let (value, status) =
                self.with_session_id(session_id, |session| Ok((ready(session), session.status())))?;
            match (value, status) {
                (Some(value), _) => return Ok(value),
                (None, ChatStatus::Failed { message }) => return Err(message),
                (None, status) if !status.is_live() => {
                    return Err("The agent exited before starting the conversation".into())
                }
                _ if Instant::now() >= deadline => {
                    return Err("The agent did not start the conversation in time".into())
                }
                _ => thread::sleep(START_POLL),
            }
        }
    }

    /// Starts a session no pane is attached to yet; a user session becomes its task agent's
    /// primary, replacing one that ended.
    pub(super) fn start_unattached<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        owner: ChatOwner,
        request: HeadlessRequest,
        policy: PermissionPolicy,
    ) -> Result<String, String> {
        let adapter = Agents::of(app).get(&owner.agent)?;
        let session_id = uuid::Uuid::new_v4().to_string();
        let target = SessionTarget::new(session_id.clone(), owner, &request.folders)?;
        let pending_resolution = policy.pending_resolution();
        let resume = request.resume;
        let chat = ChatRequest {
            cwd: target.cwd().to_string(),
            extra_dirs: target.extra_dirs(),
            pinned: resume.is_some(),
            resume: resume.clone(),
            fork: request.fork,
            handoff: None,
            permission: policy,
            output_schema: request.output_schema,
            name: request.name,
        };
        let (mut launch, handoff) =
            prepare_launch(app, adapter.as_ref(), &target.owner, chat, None)?;
        launch.command.envs(request.env);
        if !request.selection.is_empty() {
            launch.provider.require_selection(request.selection);
        }
        let handoff_link = handoff.as_ref().map(|handoff| handoff.link.clone());
        let setup = session_setup(app, self, &target, pending_resolution, handoff_link, resume)?;
        let session = start_session(&target.owner, launch, handoff, setup)?;
        let replaced =
            self.sessions
                .lock()
                .unwrap()
                .insert(session_id.clone(), target.owner, session);
        if let Some(replaced) = replaced {
            replaced.terminate();
        }
        Ok(session_id)
    }

    /// Changes the model and effort of a session that takes messages, the effort once the agent
    /// adopted the model that offers it.
    pub(super) fn configure_agent(
        &self,
        session_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
        deadline: Instant,
    ) -> Result<(), String> {
        let configure = |setting: ChatSetting| {
            self.with_session_id(session_id, |session| {
                session.with_provider(|provider, _, out| provider.configure(&setting, out))
            })
        };
        if let Some(model) = model {
            configure(ChatSetting::Model(model.into()))?;
            self.with_session_id(session_id, |session| {
                let refused = || format!("The agent did not switch to the model {model}");
                session.wait_configured(deadline).map_err(|_| refused())?;
                let shared = session.shared.lock().unwrap();
                let switched = shared.snapshot.controls.model.as_deref() == Some(model);
                switched.then_some(()).ok_or_else(refused)
            })?;
        }
        effort.map_or(Ok(()), |effort| {
            configure(ChatSetting::Effort(effort.into()))
        })
    }

    /// Sends `text` once the agent can take a turn and waits for the turn to end. Starting counts
    /// against `deadline` like the turn itself.
    pub fn run_turn(&self, session_id: &str, text: &str, deadline: Instant) -> TurnEnd {
        let sent = self
            .wait_started(session_id, deadline)
            .and_then(|()| self.send(session_id, text, &[]));
        match sent {
            Ok(()) => self.wait_turn(session_id, deadline),
            Err(_) if Instant::now() >= deadline => TurnEnd::TimedOut,
            Err(message) => self.session_end(session_id).unwrap_or(TurnEnd::Ended {
                code: None,
                message: Some(message),
            }),
        }
    }

    /// How a session that takes no more turns ended, which says more than why it took none.
    fn session_end(&self, session_id: &str) -> Option<TurnEnd> {
        self.with_session_id(session_id, |session| {
            let snapshot = &session.shared.lock().unwrap().snapshot;
            Ok((!snapshot.status.is_live())
                .then(|| turn_end(snapshot))
                .flatten())
        })
        .ok()
        .flatten()
    }

    /// Blocks until the turn in progress ends, the session ends or `deadline` passes.
    pub(crate) fn wait_turn(&self, session_id: &str, deadline: Instant) -> TurnEnd {
        loop {
            let snapshot = self.with_session_id(session_id, |session| {
                Ok(session.shared.lock().unwrap().snapshot.clone())
            });
            let end = match snapshot {
                Ok(snapshot) => turn_end(&snapshot),
                Err(message) => Some(TurnEnd::Ended {
                    code: None,
                    message: Some(message),
                }),
            };
            if let Some(end) = end {
                return end;
            }
            if Instant::now() >= deadline {
                return TurnEnd::TimedOut;
            }
            thread::sleep(TURN_POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    /// Stops the session and forgets it; its conversation stays remembered for resuming.
    pub fn close(&self, session_id: &str) {
        let removed = self.sessions.lock().unwrap().0.remove(session_id);
        if let Some(chat) = removed {
            chat.session.stop();
        }
    }

    /// The agent's id for the session's conversation, once the agent has reported it.
    pub fn conversation(&self, session_id: &str) -> Option<String> {
        self.with_session_id(session_id, |session| Ok(session.conversation()))
            .ok()
            .flatten()
    }

    /// Empty once the session is gone.
    pub fn settled_requests(&self, session_id: &str) -> Vec<SettledRequest> {
        self.with_session_id(session_id, |session| {
            Ok(settled_requests(&session.shared.lock().unwrap().snapshot))
        })
        .unwrap_or_default()
    }

    pub(crate) fn send(
        &self,
        session_id: &str,
        text: &str,
        images: &[ChatImage],
    ) -> Result<(), String> {
        self.with_session_id(session_id, |session| session.send(text, images))
    }

    /// Redirects the session's turn in progress with `text`; `false` when no turn is running.
    pub fn steer(&self, session_id: &str, text: &str) -> Result<bool, String> {
        self.with_session_id(session_id, |session| session.steer(text))
    }

    pub fn interrupt(&self, session_id: &str) -> Result<(), String> {
        self.with_session_id(session_id, ChatSession::interrupt)
    }

    pub(super) fn with_session_id<T>(
        &self,
        session_id: &str,
        action: impl FnOnce(&ChatSession) -> Result<T, String>,
    ) -> Result<T, String> {
        let session = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or("No chat session with this id")?;
        action(&session)
    }
}

fn turn_end(snapshot: &ChatSnapshot) -> Option<TurnEnd> {
    match &snapshot.status {
        ChatStatus::Idle if !snapshot.background_agents => {
            let error = turn_failure(snapshot);
            let blocked = error.as_deref().and_then(|error| block(snapshot, error));
            Some(blocked.unwrap_or_else(|| TurnEnd::Completed {
                reply: last_reply(snapshot),
                error,
            }))
        }
        ChatStatus::Exited { code } => Some(TurnEnd::Ended {
            code: *code,
            message: None,
        }),
        ChatStatus::Failed { message } => {
            Some(block(snapshot, message).unwrap_or_else(|| TurnEnd::Ended {
                code: None,
                message: Some(message.clone()),
            }))
        }
        _ => None,
    }
}

fn turn_failure(snapshot: &ChatSnapshot) -> Option<String> {
    let stopped = || snapshot.interrupted.then(|| TURN_STOPPED.to_string());
    snapshot.error_message().map(String::from).or_else(stopped)
}

fn block(snapshot: &ChatSnapshot, message: &str) -> Option<TurnEnd> {
    snapshot.blocked.map(|kind| {
        TurnEnd::Blocked(AgentBlock {
            kind,
            message: message.to_string(),
            renews_at: snapshot.limit_resets_at(),
        })
    })
}

fn settled_requests(snapshot: &ChatSnapshot) -> Vec<SettledRequest> {
    let denied = snapshot.denied.iter().map(|denial| SettledRequest {
        id: denial.tool_use_id.clone(),
        tool: denial.tool.clone(),
        input: Some(denial.input.clone()),
        allowed: false,
        question: false,
    });
    let unanswered = snapshot.unanswered.iter().map(|unanswered| {
        let request = &unanswered.request;
        let questions = match &request.kind {
            PendingKind::Question { questions } => serde_json::to_value(questions).ok(),
            _ => None,
        };
        SettledRequest {
            id: request.id.clone(),
            tool: request.title.clone(),
            question: questions.is_some(),
            input: questions.or_else(|| request.detail.clone().map(Value::String)),
            allowed: unanswered.resolution == PendingDefault::Allow,
        }
    });
    denied.chain(unanswered).collect()
}

fn last_reply(snapshot: &ChatSnapshot) -> Option<String> {
    snapshot
        .items
        .iter()
        .rev()
        .find(|item| item.kind == ItemKind::Assistant && item.parent.is_none())
        .map(|item| item.text.clone())
}

#[cfg(test)]
mod tests {
    use super::super::claude::ClaudeProvider;
    use super::super::model::ProviderOutput;
    use super::super::model::{
        ChatItem, DetailFormat, PendingKind, PendingRequest, PermissionDenial, Question,
        UnansweredRequest,
    };
    use super::super::test_support::{insert_live_session, set_turn};
    use super::super::Shared;
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use wtm_base::agent_session::BlockKind;

    const SESSION: &str = "t1:claude";

    fn live_registry() -> ChatRegistry {
        let registry = ChatRegistry::default();
        insert_live_session(&registry, "t1", "claude", None);
        registry
    }

    fn snapshot(status: ChatStatus) -> ChatSnapshot {
        let mut snapshot = ChatSnapshot::new(1);
        snapshot.status = status;
        snapshot
    }

    #[test]
    fn a_started_conversation_is_awaited_until_the_agent_reports_it_or_ends() {
        let registry = ChatRegistry::default();
        insert_live_session(&registry, "task", "claude", None);
        let session = "task:claude";
        let soon = || Instant::now() + START_POLL;
        assert_eq!(
            registry.wait_for(session, soon(), ChatSession::conversation),
            Err("The agent did not start the conversation in time".into())
        );
        let set_status = |status: ChatStatus| {
            registry
                .with_session_id(session, |session| {
                    session.shared.lock().unwrap().snapshot.status = status;
                    Ok(())
                })
                .unwrap()
        };
        set_status(ChatStatus::Exited { code: Some(1) });
        assert_eq!(
            registry.wait_for(session, soon(), ChatSession::conversation),
            Err("The agent exited before starting the conversation".into())
        );
        set_status(ChatStatus::Failed {
            message: "boom".into(),
        });
        assert_eq!(
            registry.wait_for(session, soon(), ChatSession::conversation),
            Err("boom".into())
        );
        assert_eq!(
            registry.wait_for("missing", soon(), ChatSession::conversation),
            Err("No chat session with this id".into())
        );
        insert_live_session(&registry, "task", "codex", Some("thread"));
        assert_eq!(
            registry.wait_for("task:codex", soon(), ChatSession::conversation),
            Ok("thread".into())
        );
    }

    #[test]
    fn a_start_that_failed_tells_why() {
        let registry = live_registry();
        registry
            .with_session_id(SESSION, |session| {
                session.shared.lock().unwrap().snapshot.status = ChatStatus::Failed {
                    message: "no such model".into(),
                };
                Ok(())
            })
            .unwrap();
        assert_eq!(
            registry.wait_started(SESSION, Instant::now()),
            Err("no such model".into())
        );
    }

    #[test]
    fn a_turn_ends_when_the_agent_is_idle_without_background_agents() {
        let mut idle = snapshot(ChatStatus::Idle);
        idle.items = vec![
            ChatItem::new("a1", ItemKind::Assistant, "first"),
            ChatItem::new("a2", ItemKind::Assistant, "last"),
            ChatItem::new("a3", ItemKind::Assistant, "subagent").with_parent(Some("run")),
            ChatItem::new("c1", ItemKind::Command, "ls"),
        ];
        assert_eq!(
            turn_end(&idle),
            Some(TurnEnd::Completed {
                reply: Some("last".into()),
                error: None
            })
        );
        idle.background_agents = true;
        assert_eq!(turn_end(&idle), None);
        assert_eq!(turn_end(&snapshot(ChatStatus::Busy)), None);
        assert_eq!(
            turn_end(&snapshot(ChatStatus::Exited { code: Some(2) })),
            Some(TurnEnd::Ended {
                code: Some(2),
                message: None
            })
        );
        assert_eq!(
            turn_end(&snapshot(ChatStatus::Failed {
                message: "boom".into()
            })),
            Some(TurnEnd::Ended {
                code: None,
                message: Some("boom".into())
            })
        );
    }

    #[test]
    fn waiting_for_a_turn_stops_at_its_end_the_deadline_or_a_missing_session() {
        let registry = live_registry();
        let soon = || Instant::now() + Duration::from_millis(300);
        assert_eq!(
            registry.wait_turn(SESSION, soon()),
            TurnEnd::Completed {
                reply: None,
                error: None
            }
        );
        set_turn(&registry, "t1", "claude", true);
        assert_eq!(registry.wait_turn(SESSION, soon()), TurnEnd::TimedOut);
        assert_eq!(
            registry.wait_turn("missing", soon()),
            TurnEnd::Ended {
                code: None,
                message: Some("No chat session with this id".into())
            }
        );
    }

    #[test]
    fn settled_requests_list_denials_then_unanswered_requests() {
        let registry = live_registry();
        assert_eq!(registry.settled_requests("missing"), []);
        registry
            .with_session_id(SESSION, |session| {
                let snapshot = &mut session.shared.lock().unwrap().snapshot;
                snapshot.denied.push(PermissionDenial {
                    tool_use_id: "tu1".into(),
                    tool: "Bash".into(),
                    input: serde_json::json!({ "command": "gh pr list" }),
                });
                snapshot.unanswered.push(UnansweredRequest {
                    request: PendingRequest {
                        id: "r1".into(),
                        title: "Allow WebFetch?".into(),
                        detail: Some("https://example.com".into()),
                        format: DetailFormat::Text,
                        kind: PendingKind::Unsupported,
                    },
                    resolution: PendingDefault::Allow,
                });
                snapshot.unanswered.push(UnansweredRequest {
                    request: PendingRequest {
                        id: "r2".into(),
                        title: "Question".into(),
                        detail: None,
                        format: DetailFormat::Text,
                        kind: PendingKind::Question {
                            questions: vec![Question {
                                id: "q1".into(),
                                header: "Base".into(),
                                question: "Which base branch?".into(),
                                options: Vec::new(),
                                allow_other: true,
                                multi_select: false,
                                secret: false,
                            }],
                        },
                    },
                    resolution: PendingDefault::Deny,
                });
                Ok(())
            })
            .unwrap();
        assert_eq!(
            registry.settled_requests(SESSION),
            [
                SettledRequest {
                    id: "tu1".into(),
                    tool: "Bash".into(),
                    input: Some(serde_json::json!({ "command": "gh pr list" })),
                    allowed: false,
                    question: false,
                },
                SettledRequest {
                    id: "r1".into(),
                    tool: "Allow WebFetch?".into(),
                    input: Some(Value::String("https://example.com".into())),
                    allowed: true,
                    question: false,
                },
                SettledRequest {
                    id: "r2".into(),
                    tool: "Question".into(),
                    input: Some(serde_json::json!([{
                        "id": "q1",
                        "header": "Base",
                        "question": "Which base branch?",
                        "options": [],
                        "allowOther": true,
                        "multiSelect": false,
                        "secret": false,
                    }])),
                    allowed: false,
                    question: true,
                },
            ]
        );
    }

    #[test]
    fn sessions_are_configured_and_closed_by_id() {
        let registry = live_registry();
        assert_eq!(
            registry.configure_agent(SESSION, Some("opus"), None, Instant::now()),
            Err("The agent did not switch to the model opus".into())
        );
        for effort in [Some("high"), None] {
            registry
                .configure_agent(SESSION, None, effort, Instant::now())
                .unwrap();
        }
        assert!(registry
            .configure_agent("missing", Some("opus"), None, Instant::now())
            .is_err());
        registry.close(SESSION);
        registry.close(SESSION);
        assert!(registry.send(SESSION, "hello", &[]).is_err());
    }

    #[test]
    fn steering_reaches_only_a_turn_in_progress() {
        let registry = live_registry();
        assert_eq!(registry.steer(SESSION, "use rebase"), Ok(false));
        set_turn(&registry, "t1", "claude", true);
        assert_eq!(registry.steer(SESSION, "use rebase"), Ok(true));
        assert!(registry.steer("missing", "use rebase").is_err());
    }

    /// A live session driven by the Claude provider, fed what the agent prints by `agent_prints`.
    fn claude_registry() -> Arc<ChatRegistry> {
        let registry = live_registry();
        registry
            .with_session_id(SESSION, |session| {
                session.shared.lock().unwrap().provider =
                    Box::new(ClaudeProvider::new("s1".into()));
                Ok(())
            })
            .unwrap();
        Arc::new(registry)
    }

    fn agent_prints(registry: &ChatRegistry, line: Value) {
        registry
            .with_session_id(SESSION, |session| {
                let mut state = session.shared.lock().unwrap();
                let mut out = ProviderOutput::default();
                let Shared {
                    provider, snapshot, ..
                } = &mut *state;
                provider.handle_line(&line.to_string(), snapshot, &mut out);
                state.commit(out, &*session.remember, &session.notify);
                Ok(())
            })
            .unwrap();
    }

    fn interrupted_result() -> Value {
        json!({
            "type": "result", "subtype": "error_during_execution", "is_error": true,
            "stop_reason": "tool_use", "terminal_reason": "aborted_tools",
            "errors": ["[ede_diagnostic] result_type=user last_content_type=n/a stop_reason=tool_use"],
        })
    }

    #[test]
    fn a_steer_cut_keeps_the_turn_waiting_for_the_one_that_follows() {
        let registry = claude_registry();
        registry.send(SESSION, "rebase the branch", &[]).unwrap();
        let waiter = {
            let registry = registry.clone();
            thread::spawn(move || {
                registry.wait_turn(SESSION, Instant::now() + Duration::from_secs(10))
            })
        };
        assert_eq!(registry.steer(SESSION, "use merge instead"), Ok(true));
        agent_prints(&registry, interrupted_result());
        thread::sleep(TURN_POLL * 2);
        assert!(!waiter.is_finished());

        agent_prints(
            &registry,
            json!({ "type": "assistant", "message": { "id": "m1", "content": [{ "type": "text", "text": "Merged." }] } }),
        );
        agent_prints(
            &registry,
            json!({ "type": "result", "subtype": "success", "is_error": false, "terminal_reason": "completed" }),
        );
        assert_eq!(
            waiter.join().unwrap(),
            TurnEnd::Completed {
                reply: Some("Merged.".into()),
                error: None
            }
        );
    }

    #[test]
    fn a_finished_turn_with_unchecked_actions_does_not_end_as_an_error() {
        let registry = claude_registry();
        registry.send(SESSION, "rebase the branch", &[]).unwrap();
        agent_prints(
            &registry,
            json!({ "type": "assistant", "message": { "id": "m1", "content": [{ "type": "text", "text": "Rebased." }] } }),
        );
        agent_prints(
            &registry,
            json!({
                "type": "result", "subtype": "success", "is_error": true, "result": "Rebased.",
                "permission_denials": [{
                    "tool_name": "Bash", "tool_use_id": "tu1", "tool_input": { "command": "ls" },
                    "auto_mode_unchecked": "no_verdict",
                }],
            }),
        );
        assert_eq!(
            registry.wait_turn(SESSION, Instant::now() + Duration::from_secs(10)),
            TurnEnd::Completed {
                reply: Some("Rebased.".into()),
                error: None
            }
        );
    }

    #[test]
    fn a_stopped_turn_ends_as_an_error_and_the_next_one_clears_it() {
        let registry = claude_registry();
        registry.send(SESSION, "rebase the branch", &[]).unwrap();
        registry.interrupt(SESSION).unwrap();
        agent_prints(&registry, interrupted_result());
        let soon = Instant::now() + Duration::from_millis(300);
        assert_eq!(
            registry.wait_turn(SESSION, soon),
            TurnEnd::Completed {
                reply: None,
                error: Some(TURN_STOPPED.into())
            }
        );
        registry.send(SESSION, "try again", &[]).unwrap();
        agent_prints(
            &registry,
            json!({ "type": "result", "subtype": "success", "is_error": false }),
        );
        assert_eq!(
            registry.wait_turn(SESSION, soon),
            TurnEnd::Completed {
                reply: None,
                error: None
            }
        );
    }

    fn blocked(kind: BlockKind, message: &str, renews_at: Option<i64>) -> TurnEnd {
        TurnEnd::Blocked(AgentBlock {
            kind,
            message: message.into(),
            renews_at,
        })
    }

    #[test]
    fn a_turn_the_service_refused_ends_blocked_and_the_next_one_clears_it() {
        let registry = claude_registry();
        let soon = || Instant::now() + Duration::from_secs(10);
        registry.send(SESSION, "review the branch", &[]).unwrap();
        for line in [
            json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "rejected", "resetsAt": 1_790_809_800 } }),
            json!({ "type": "assistant", "error": "rate_limit", "message": { "id": "m1", "content": [{ "type": "text", "text": "You've hit your limit" }] } }),
            json!({ "type": "result", "is_error": true, "result": "You've hit your limit" }),
        ] {
            agent_prints(&registry, line);
        }
        assert_eq!(
            registry.wait_turn(SESSION, soon()),
            blocked(
                BlockKind::UsageLimit,
                "You've hit your limit",
                Some(1_790_809_800)
            )
        );
        registry.send(SESSION, "try again", &[]).unwrap();
        agent_prints(
            &registry,
            json!({ "type": "result", "is_error": true, "result": "API Error: overloaded" }),
        );
        assert_eq!(
            registry.wait_turn(SESSION, soon()),
            TurnEnd::Completed {
                reply: Some("You've hit your limit".into()),
                error: Some("API Error: overloaded".into())
            }
        );
    }

    #[test]
    fn a_session_that_ended_before_its_turn_tells_why() {
        let registry = live_registry();
        let end_as = |status: ChatStatus, blocked| {
            registry
                .with_session_id(SESSION, |session| {
                    let snapshot = &mut session.shared.lock().unwrap().snapshot;
                    snapshot.status = status;
                    snapshot.blocked = blocked;
                    Ok(())
                })
                .unwrap();
            registry.run_turn(SESSION, "review", Instant::now() + Duration::from_secs(10))
        };
        let failed = || ChatStatus::Failed {
            message: "Codex is not signed in".into(),
        };
        assert_eq!(
            end_as(failed(), Some(BlockKind::SignedOut)),
            blocked(BlockKind::SignedOut, "Codex is not signed in", None)
        );
        assert_eq!(
            end_as(failed(), None),
            TurnEnd::Ended {
                code: None,
                message: Some("Codex is not signed in".into())
            }
        );
    }
}
