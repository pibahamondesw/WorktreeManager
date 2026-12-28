//! Tokens and estimated cost of an automation run. Kept outside automations and token usage, so
//! neither depends on the other.

use std::collections::BTreeSet;

use tauri::{AppHandle, Runtime};

use super::automations::store::{
    events::{LoggedEvent, RunEvent, RunState},
    RunStore,
};
use super::token_usage::{read_history, TokenUsage, UsageHistory};

/// Counts the run's conversations only while it ran: the task's chat may go on with one of them
/// before or after.
fn run_usage(
    history: &UsageHistory,
    store: &RunStore,
    name: &str,
    run_id: &str,
) -> Result<TokenUsage, String> {
    let run = store.run(name, run_id)?;
    let conversations = run_conversations(&store.events(name, run_id)?);
    let seconds = |millis: u64| (millis / 1000) as i64;
    let started = run.claimed_at_ms.map_or(i64::MIN, seconds);
    let ended = run.ended_at_ms.map_or(i64::MAX, seconds);
    history.conversations(conversations, &run_tasks(&run), started..=ended)
}

/// A step that resumed after a restart may have left more than one conversation.
fn run_conversations(events: &[LoggedEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|logged| match &logged.event {
            RunEvent::SessionStarted {
                conversation_id, ..
            } => conversation_id.clone(),
            _ => None,
        })
        .collect()
}

fn run_tasks(run: &RunState) -> BTreeSet<&String> {
    run.task_id
        .iter()
        .chain(run.items.iter().filter_map(|item| item.task_id.as_ref()))
        .collect()
}

#[tauri::command]
pub async fn token_usage_run<R: Runtime>(
    app: AppHandle<R>,
    name: String,
    run_id: String,
) -> Result<TokenUsage, String> {
    let store = RunStore::of(&app)?;
    read_history(&app, move |history| {
        run_usage(&history, &store, &name, &run_id)
    })
    .await
}

#[cfg(test)]
mod tests;
