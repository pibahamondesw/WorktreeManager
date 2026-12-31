//! Keeps a panic over what one agent sent within its own chat.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::Value;

use super::model::{ChatStatus, ProviderOutput};
use super::{ChatSession, Notify, Remember, Shared};

const UNREADABLE: &str = "The app could not read a message from the agent";

/// Where each agent's protocol names the type of a message.
const TYPE_FIELDS: [&str; 7] = [
    "/type",
    "/subtype",
    "/event/type",
    "/request/subtype",
    "/method",
    "/params/item/type",
    "/params/update/sessionUpdate",
];

/// The type of an agent's message, to log it without its content.
pub(super) fn message_type(line: &str) -> String {
    let message: Value = serde_json::from_str(line).unwrap_or_default();
    let named: Vec<_> = TYPE_FIELDS
        .iter()
        .filter_map(|field| message.pointer(field)?.as_str())
        .collect();
    if named.is_empty() {
        return "untyped".into();
    }
    named.join(" ")
}

/// Runs `work` and tells whether it ended without a panic.
pub(super) fn completes(work: impl FnOnce()) -> bool {
    catch_unwind(AssertUnwindSafe(work)).is_ok()
}

/// Locks what must stay reachable to stop an agent, even after a panic while it was held.
pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// Closes the session on its own, whatever state its provider is in.
    pub(super) fn end(
        &mut self,
        reason: &str,
        status: ChatStatus,
        remember: &Remember,
        notify: &Notify,
    ) {
        let mut out = ProviderOutput {
            completes_turn: self.turns.turn_open(),
            ..Default::default()
        };
        completes(|| self.provider.shutdown(reason, &mut out));
        out.writes.clear();
        out.status(status);
        self.stdin = None;
        self.commit(out, &**remember, notify);
    }
}

impl ChatSession {
    /// Takes in what the agent sent, as `read` interprets it, and tells whether the session goes
    /// on. A panic stops this chat's agent, so it changes nothing more, and fails the chat.
    pub(super) fn receive(
        &self,
        message_type: impl FnOnce() -> String,
        read: impl FnOnce(&mut Shared, &mut ProviderOutput),
    ) -> bool {
        let mut state = self.shared.lock().unwrap();
        if !state.snapshot.status.is_live() {
            return false;
        }
        let was_read = completes(|| {
            let mut out = ProviderOutput::default();
            read(&mut state, &mut out);
            state.commit(out, &*self.remember, &self.notify);
        });
        if was_read {
            return true;
        }
        let (agent, message_type) = (&self.agent, message_type());
        log::error!("{agent} chat stopped by a panic reading a message of type {message_type}");
        self.stop_agent();
        let failed = ChatStatus::Failed {
            message: UNREADABLE.into(),
        };
        state.end("unreadable message", failed, &self.remember, &self.notify);
        false
    }

    pub(super) fn stop_agent(&self) {
        if let Some(mut process) = locked(&self.process).take() {
            process.terminate();
        }
    }
}
