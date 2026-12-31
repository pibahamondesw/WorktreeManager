use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, Runtime, State};

use super::super::agents::{AgentAdapter, Agents, ForkLaunch, ForkMethod, ForkRequest};
use super::idle::wake;
use super::{
    blocking, checkpoints, conversation_store, handoff_store, has_messages, model, start_session,
    tabs, turns, ChatOwner, ChatRegistry, ChatStatus, Conversation, ConversationFork,
    ProviderOutput, SessionSetup, Shared,
};

fn history_item(
    snapshot: &model::ChatSnapshot,
    history_busy: bool,
    generation: u64,
    item_id: &str,
) -> Result<model::ChatItem, String> {
    if snapshot.generation != generation {
        return Err("The conversation changed; select the message again".into());
    }
    if !snapshot.status.is_idle() || !snapshot.pending.is_empty() || history_busy {
        return Err("Wait for the agent and your commands to stop before changing history".into());
    }
    snapshot
        .item(item_id)
        .filter(|item| is_own_user_message(item))
        .cloned()
        .ok_or("Unknown user message".into())
}

/// Messages carried over from another agent's conversation are read-only.
fn is_own_user_message(item: &model::ChatItem) -> bool {
    item.kind == model::ItemKind::User && item.origin.is_none()
}

#[tauri::command(async)]
pub fn chat_rewind_preview(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    generation: u64,
    item_id: String,
    tab: Option<String>,
) -> Result<checkpoints::RewindPreview, String> {
    registry.with_session(&task_id, &tabs::slot(&agent, tab.as_deref()), |session| {
        let state = session.shared.lock().unwrap();
        let busy = state.history_busy || !state.shells.is_empty();
        let item = history_item(&state.snapshot, busy, generation, &item_id)?;
        state.turns.rewind_target(&item)?.preview()
    })
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserMessage {
    id: String,
    text: String,
    restores_code: bool,
}

#[derive(Debug, serde::Serialize)]
pub struct UserMessages {
    generation: u64,
    messages: Vec<UserMessage>,
}

/// The messages of a tab's open chat that `chat_history` can go back to.
#[tauri::command(async)]
pub fn chat_user_messages(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    tab: Option<String>,
) -> Result<UserMessages, String> {
    let slot = tabs::slot(&agent, tab.as_deref());
    if registry.sessions.lock().unwrap().driven(&task_id, &slot) {
        return Err(super::AUTOMATION_DRIVES_TAB.into());
    }
    registry.with_session(&task_id, &slot, |session| {
        let state = session.shared.lock().unwrap();
        let messages = state
            .snapshot
            .items
            .iter()
            .filter(|item| is_own_user_message(item))
            .map(|item| UserMessage {
                id: item.id.clone(),
                text: item.text.clone(),
                restores_code: item.checkpoint.is_some(),
            })
            .collect();
        Ok(UserMessages {
            generation: state.snapshot.generation,
            messages,
        })
    })
}

#[derive(Clone, Copy, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum HistoryAction {
    Code,
    Conversation,
    Both,
}

struct HistoryGuard(Arc<Mutex<Shared>>);

impl Drop for HistoryGuard {
    fn drop(&mut self) {
        self.0.lock().unwrap().history_busy = false;
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn chat_history<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    generation: u64,
    item_id: String,
    action: HistoryAction,
    confirmation: Option<String>,
    tab: Option<String>,
) -> Result<(), String> {
    let adapter = Agents::of(&app).get(&agent)?;
    let fork_method = adapter.fork_method();
    let tab = tabs::extra_tab(tab.as_deref());
    let slot = tabs::slot(&agent, tab);
    let item_id =
        registry.with_session(&task_id, &slot, |session| Ok(session.replayed_id(item_id)))?;
    wake(app.clone(), task_id.clone(), slot.clone()).await?;
    let key = (task_id.clone(), slot.clone());
    let open_lock = registry.open_lock(&key);
    let _opening = open_lock.lock().await;
    let (shared, remember, notify, rewind, peers) = {
        let sessions = registry.sessions.lock().unwrap();
        let (_, session) = sessions
            .primary(&task_id, &slot)
            .ok_or("No chat session for this task")?;
        (|| -> Result<_, String> {
            let mut state = session.shared.lock().unwrap();
            let busy = state.history_busy || !state.shells.is_empty();
            let item = history_item(&state.snapshot, busy, generation, &item_id)?;
            let rewind = if action != HistoryAction::Conversation {
                let rewind = state.turns.rewind_target(&item)?;
                let token = confirmation
                    .as_deref()
                    .ok_or("Confirm the file changes before restoring code")?;
                rewind.validate(token)?;
                Some(rewind)
            } else {
                None
            };
            let mut peers = Vec::new();
            if action != HistoryAction::Conversation {
                for (owner, other) in sessions
                    .sessions()
                    .filter(|(_, other)| !Arc::ptr_eq(&other.shared, &session.shared))
                {
                    let peer = other.shared.lock().unwrap();
                    if peer.turns.shares_folders(&state.turns) {
                        if peer.history_busy
                            || matches!(
                                peer.snapshot.status,
                                ChatStatus::Busy | ChatStatus::Starting
                            )
                            || peer.waiting()
                            || !peer.shells.is_empty()
                        {
                            return Err(format!(
                                "Stop {} on task {} before restoring shared files",
                                owner.agent, owner.task_id
                            ));
                        }
                        peers.push(other.shared.clone());
                    }
                }
            }
            for peer in &peers {
                peer.lock().unwrap().history_busy = true;
            }
            state.history_busy = true;
            Ok((
                session.shared.clone(),
                session.remember.clone(),
                session.notify.clone(),
                rewind,
                peers,
            ))
        })()?
    };
    let _guard = HistoryGuard(shared.clone());
    let _peer_guards = peers.into_iter().map(HistoryGuard).collect::<Vec<_>>();
    let mut replacement = None;
    if action != HistoryAction::Code {
        if fork_method == ForkMethod::InSession {
            let timeout = registry.history_timeout;
            let (reply, receive) = std::sync::mpsc::channel();
            {
                let mut state = shared.lock().unwrap();
                let mut out = ProviderOutput::default();
                state.provider.fork(&item_id, &mut out)?;
                state.history_reply = Some(reply);
                state.commit(out, &*remember, &notify);
            }
            let result = blocking(move || {
                receive
                    .recv_timeout(timeout)
                    .map_err(|_| "Timed out forking the conversation".to_string())?
            })
            .await;
            if let Err(error) = result {
                if shared.lock().unwrap().history_reply.is_some() {
                    registry.with_session(&task_id, &slot, |session| {
                        session.terminate();
                        Ok(())
                    })?;
                }
                return Err(error);
            }
        } else {
            let (folders, conversation, previous_items, handoff, item_id) = {
                let state = shared.lock().unwrap();
                let agent_item = state.provider.agent_message_id(&item_id);
                (
                    state.turns.folders().to_vec(),
                    state
                        .turns
                        .conversation()
                        .map(String::from)
                        .ok_or("Conversation is unavailable")?,
                    state.snapshot.items.clone(),
                    state.handoff.clone(),
                    agent_item.unwrap_or_else(|| item_id.clone()),
                )
            };
            let cwd = folders.first().cloned().ok_or("No task folders")?;
            let pending_source = conversation_store(&app)?
                .entry(&task_id, &slot, &cwd)
                .and_then(|entry| entry.fork)
                .map(|fork| fork.source);
            let fork_item = item_id.clone();
            let fork_id = uuid::Uuid::new_v4().to_string();
            let fork_owner = ChatOwner::user(&task_id, &agent, tab);
            let fork_notify = notify.clone();
            let fork_remember = remember.clone();
            let fork_generation = registry.generation.fetch_add(1, Ordering::SeqCst) + 1;
            let app_data = app.path().app_data_dir().map_err(|e| e.to_string())?;
            let history_timeout = registry.history_timeout;
            let fork_idle = super::idle::IdlePolicy::of(&app);
            let mut extra_dirs = super::peer_dirs(&folders);
            super::pastes::add_task_pastes_dir(&app, &task_id, &mut extra_dirs);
            let fork_adapter = adapter.clone();
            let (new_session, conversation, new_id) = blocking(move || {
                let ForkLaunch {
                    mut launch,
                    source: conversation,
                    conversation: new_id,
                    copied,
                } = fork_adapter.fork_launch(ForkRequest {
                    cwd: &cwd,
                    extra_dirs: &extra_dirs,
                    fork_id: &fork_id,
                    source: &conversation,
                    pending_source: pending_source.as_deref(),
                    item_id: &item_id,
                    handoff: handoff.as_ref().map(|handoff| handoff.digest.as_str()),
                })?;
                let started = (|| {
                    let mut turns = turns::TurnTracker::new(
                        checkpoints::Checkpoints::new(&app_data),
                        folders,
                        Some(new_id.clone()),
                    );
                    turns.carry(&conversation, &copied)?;
                    turns.copy_fork(&mut launch.history, Some(&conversation), |id| {
                        previous_items
                            .iter()
                            .find(|prior| prior.id == id)
                            .and_then(|prior| prior.checkpoint.clone())
                    })?;
                    let setup = SessionSetup {
                        agent: fork_owner.agent.clone(),
                        generation: fork_generation,
                        turns,
                        remember: fork_remember,
                        notify: fork_notify,
                        pending_resolution: None,
                        questions: Some(
                            super::questions::QuestionLog::new(&app_data)
                                .for_task(&fork_owner.task_id),
                        ),
                        idle: Some(fork_idle),
                    };
                    let session = start_session(&fork_owner, launch, handoff, setup)?;
                    let deadline = Instant::now() + history_timeout;
                    loop {
                        match session.status() {
                            ChatStatus::Idle => break,
                            ChatStatus::Starting if Instant::now() < deadline => {
                                thread::sleep(Duration::from_millis(20))
                            }
                            status => {
                                session.terminate();
                                return Err(format!("The fork could not start: {status:?}"));
                            }
                        }
                    }
                    session.shared.lock().unwrap().history_busy = true;
                    Ok(session)
                })();
                match started {
                    Ok(session) => Ok((session, conversation, new_id)),
                    Err(error) => {
                        let _ = fork_adapter.archive_session(&cwd, &new_id);
                        Err(error)
                    }
                }
            })
            .await?;
            let fork_record = ConversationFork {
                source: conversation,
                item_id: fork_item,
            };
            replacement = Some((new_id, new_session, fork_record));
        }
    }
    let unused_fork = replacement.as_ref().map(|(id, session, _)| {
        let cwd = session.shared.lock().unwrap().turns.folders()[0].clone();
        (cwd, id.clone())
    });
    let settled = (|| {
        let mut sessions = registry.sessions.lock().unwrap();
        let active = sessions
            .primary(&task_id, &slot)
            .filter(|(_, session)| {
                Arc::ptr_eq(&session.shared, &shared) && session.status().is_live()
            })
            .map(|(id, _)| id.clone());
        let Some(session_id) = active else {
            if let Some((_, session, _)) = replacement {
                session.terminate();
            }
            return Err("The chat was closed during this action".into());
        };
        let restored = if let Some(rewind) = &rewind {
            rewind.restore(confirmation.as_deref().unwrap())
        } else {
            Ok(String::new())
        };
        let backup = match restored {
            Ok(backup) => backup,
            Err(error) => {
                if let Some((_, session, _)) = replacement {
                    session.terminate();
                }
                return Err(
                    if fork_method == ForkMethod::InSession && action == HistoryAction::Both {
                        format!("Conversation forked, but code was not fully restored: {error}")
                    } else {
                        error
                    },
                );
            }
        };
        let previous = if let Some((id, session, fork)) = replacement {
            let (cwd, link, written) = {
                let state = session.shared.lock().unwrap();
                let link = state.handoff.as_ref().map(|handoff| handoff.link.clone());
                (
                    state.turns.folders()[0].clone(),
                    link,
                    has_messages(&state.snapshot.items),
                )
            };
            if let (Some(link), Ok(store)) = (link, handoff_store(&app)) {
                store.link(&task_id, &agent, &id, &link);
            }
            let saved = conversation_store(&app).and_then(|store| {
                store.remember(
                    &task_id,
                    &slot,
                    Conversation {
                        conversation_id: id,
                        cwd,
                        fork: Some(fork),
                        written,
                    },
                )
            });
            if let Err(error) = saved {
                session.terminate();
                return Err(format!(
                    "Could not save the fork: {error}. Recovery checkpoint: {backup}"
                ));
            }
            session.shared.lock().unwrap().history_busy = false;
            let owner = ChatOwner::user(&task_id, &agent, tab);
            sessions.insert(session_id, owner, session)
        } else {
            if action != HistoryAction::Code {
                let state = shared.lock().unwrap();
                conversation_store(&app)?.remember(
                    &task_id,
                    &slot,
                    Conversation {
                        conversation_id: state
                            .turns
                            .conversation()
                            .map(String::from)
                            .ok_or("Fork has no conversation ID")?,
                        cwd: state.turns.folders()[0].clone(),
                        fork: None,
                        written: has_messages(&state.snapshot.items),
                    },
                )?;
            }
            None
        };
        Ok((backup, previous))
    })();
    let (backup, previous) = match settled {
        Ok(settled) => settled,
        Err(error) => {
            if let Some((cwd, id)) = unused_fork {
                discard_unused_fork(adapter, cwd, id).await;
            }
            return Err(error);
        }
    };
    if let Some(previous) = previous {
        blocking(move || {
            previous.terminate();
            Ok(())
        })
        .await?;
    }
    if !backup.is_empty() {
        registry.with_session(&task_id, &slot, |session| {
            let mut state = session.shared.lock().unwrap();
            let mut out = ProviderOutput::default();
            out.upsert(model::ChatItem::new(
                format!("rewind-{backup}"),
                model::ItemKind::Notice,
                format!("Code restored. Recovery checkpoint: {backup}"),
            ));
            state.commit(out, &*remember, &notify);
            Ok(())
        })?;
    }
    Ok(())
}

/// Best effort: the copy only clutters the agent's conversation list, so its cleanup never
/// replaces the error that left it unused.
async fn discard_unused_fork(adapter: Arc<dyn AgentAdapter>, cwd: String, id: String) {
    let _ = blocking(move || adapter.archive_session(&cwd, &id)).await;
}

#[cfg(test)]
mod tests {
    use super::model::{
        ChatItem, ChatSnapshot, DetailFormat, ItemKind, PendingKind, PendingRequest,
    };
    use super::*;

    #[test]
    fn history_actions_require_the_current_idle_generation_and_a_user_message() {
        let mut snapshot = ChatSnapshot::new(7);
        snapshot.status = ChatStatus::Idle;
        snapshot
            .items
            .push(ChatItem::new("u1", ItemKind::User, "change it"));
        snapshot
            .items
            .push(ChatItem::new("a1", ItemKind::Assistant, "done"));
        assert!(history_item(&snapshot, false, 7, "u1").is_ok());
        assert!(history_item(&snapshot, false, 6, "u1").is_err());
        assert!(history_item(&snapshot, false, 7, "a1").is_err());
        assert!(history_item(&snapshot, false, 7, "missing").is_err());
        assert!(history_item(&snapshot, true, 7, "u1").is_err());
        snapshot.status = ChatStatus::Busy;
        assert!(history_item(&snapshot, false, 7, "u1").is_err());
        snapshot.status = ChatStatus::Idle;
        snapshot.pending.push(PendingRequest {
            id: "approval".into(),
            title: "Run".into(),
            detail: None,
            format: DetailFormat::Text,
            kind: PendingKind::Unsupported,
        });
        assert!(history_item(&snapshot, false, 7, "u1").is_err());
    }
}
