//! Live sessions for the tests of this crate and the app.

use std::process::Command;

#[cfg(test)]
pub(crate) use super::model::{
    ChatEvent, ChatProvider, ChatResponse, ChatSnapshot, PendingKind, ProviderOutput,
};

use super::claude::ClaudeProvider;
pub(crate) use super::model::ChatStatus;
use super::{tabs, ChatOwner, ChatRegistry, ChatSession, SessionSetup};

pub fn insert_live_session(
    registry: &ChatRegistry,
    task_id: &str,
    agent: &str,
    conversation: Option<&str>,
) {
    insert_live_tab_session(registry, task_id, agent, None, conversation);
}

pub fn insert_live_tab_session(
    registry: &ChatRegistry,
    task_id: &str,
    agent: &str,
    tab: Option<&str>,
    conversation: Option<&str>,
) {
    let mut command = Command::new("/bin/sleep");
    command.arg("60");
    let setup = SessionSetup {
        agent: agent.into(),
        generation: 7,
        turns: Default::default(),
        remember: std::sync::Arc::new(drop),
        notify: std::sync::Arc::new(drop),
        pending_resolution: None,
        questions: None,
        idle: None,
    };
    let provider = Box::new(ClaudeProvider::new("conv".into()));
    let session = ChatSession::spawn(command, provider, setup).unwrap();
    {
        let turns = &mut session.shared.lock().unwrap().turns;
        match conversation {
            Some(id) => {
                turns.change_conversation(id.into());
            }
            None => *turns = Default::default(),
        }
    }
    let slot = tabs::slot(agent, tab);
    registry.sessions.lock().unwrap().insert(
        format!("{task_id}:{slot}"),
        ChatOwner::user(task_id, agent, tab),
        session,
    );
    set_turn(registry, task_id, &slot, false);
}

pub fn set_turn(registry: &ChatRegistry, task_id: &str, agent: &str, in_progress: bool) {
    let status = if in_progress {
        ChatStatus::Busy
    } else {
        ChatStatus::Idle
    };
    registry
        .with_session(task_id, agent, |session| {
            set_status(session, status);
            Ok(())
        })
        .unwrap();
}

pub(crate) fn set_status(session: &ChatSession, status: ChatStatus) {
    let mut state = session.shared.lock().unwrap();
    state.snapshot.status = status;
    session.publish(&state);
}
