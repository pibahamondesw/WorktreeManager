//! Tokens and estimated cost of an automation run. Kept outside automations and token usage, so
//! neither depends on the other.

use std::collections::BTreeSet;

use tauri::{AppHandle, Runtime};

use super::automations::routine::{Spending, SpendingScope};
use super::automations::store::{
    events::{ItemState, ItemStatus, LoggedEvent, RunEvent, RunOutcome, RunState},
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
    let events = store.events(name, run_id)?;
    let conversations = run_conversations(&events);
    let seconds = |millis: u64| (millis / 1000) as i64;
    let started = run.claimed_at_ms.map_or(i64::MIN, seconds);
    let ended = work_ended_at_ms(&run, &events).map_or(i64::MAX, seconds);
    history.conversations(conversations, &run_tasks(&run), started..=ended)
}

/// `None` while the run works. A campaign's run ends when it dispatches its items, which go on.
fn work_ended_at_ms(run: &RunState, events: &[LoggedEvent]) -> Option<u64> {
    if run.outcome != Some(RunOutcome::Dispatched) {
        return run.ended_at_ms;
    }
    let working = |item: &ItemState| {
        matches!(
            item.status,
            ItemStatus::Queued | ItemStatus::Active | ItemStatus::Waiting
        )
    };
    if run.items.iter().any(working) {
        return None;
    }
    events
        .iter()
        .rev()
        .find(|logged| matches!(logged.event, RunEvent::ItemStatus { .. }))
        .map(|logged| logged.at_ms)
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

/// What the `cost_usd` budgets of automations are measured with.
pub struct AgentSpending<R: Runtime>(pub AppHandle<R>);

impl<R: Runtime> Spending for AgentSpending<R> {
    fn cost(&self, scope: &SpendingScope) -> Result<f64, String> {
        let since = (scope.since_ms / 1000) as i64;
        let history = UsageHistory::of(&self.0)?;
        let (conversations, tasks) = (scope.conversations.clone(), scope.task_id.iter().collect());
        let read = history.readable_conversations(conversations, &tasks, since..=i64::MAX);
        let (usage, complete) = read?;
        if let Err(error) = complete {
            log::warn!("The cost of an automation item may lack an agent's requests: {error}");
        }
        Ok(usage.totals.cost)
    }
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
