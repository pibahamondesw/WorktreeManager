//! What a routine's `select` step does: asks its queue for one item and claims it for the run.
//! The queue is read without the automation's lock, and the item is chosen and recorded under it,
//! against what the other runs hold by then, so two runs that read at once never take the same.

use serde_json::Value;

use super::{
    active_items, choose, created_pull_requests, history, pause_completed, selector_input,
    still_active, Candidate, OpenPullRequests, SelectionPass, Selector, SelectorOutput, Worked,
};
use crate::store::events::{DefinedItem, ItemStatus, RunEvent, RunState, SkipReason, ROUTINE_ITEM};
use crate::store::RunStore;

const OPEN_PRS_FULL: &str = "pools.open_prs is full";
const ACTIVE_FULL: &str = "pools.active is full";

/// The attempt that claims the item.
pub struct Claimant<'a> {
    pub step: &'a str,
    pub attempt: u32,
    pub test: bool,
}

#[derive(Debug, PartialEq)]
pub enum Claim {
    /// Recorded in the run log as the run's item.
    Item(DefinedItem),
    /// The run has nothing to work on, and why.
    Nothing(String),
}

/// A service failure that may pass by itself leaves the run with nothing to work on: the next one
/// asks again, and the automation does not pause over it.
pub fn claim(
    pass: &SelectionPass,
    claimant: &Claimant,
    selector: &dyn Selector,
    pull_requests: &dyn OpenPullRequests,
) -> Result<Claim, String> {
    let runs = other_runs(pass)?;
    let run = pass.store.run(pass.automation, pass.run_id)?;
    let cursor = pass.store.state(pass.automation)?.cursor;
    let open = match pull_requests.open(&created_pull_requests(&runs)) {
        Ok(open) => open,
        Err(error) if error.is_temporary() => return Ok(Claim::Nothing(String::from(error))),
        Err(error) => return Err(error.into()),
    };
    if open.len() as u64 >= pass.policy.open_prs {
        return Ok(Claim::Nothing(OPEN_PRS_FULL.into()));
    }
    if pool_is_full(&runs, pass.policy.active_pool) {
        return Ok(Claim::Nothing(ACTIVE_FULL.into()));
    }
    let input = selector_input(&runs, &run, 1, open, cursor.clone());
    let (candidates, next_cursor, reason) = match selector.select(&input) {
        Err(error) if error.is_temporary() => return Ok(Claim::Nothing(String::from(error))),
        Err(error) => return Err(error.into()),
        Ok(SelectorOutput::AgentOut(reason)) => return Ok(Claim::Nothing(agent_out(reason))),
        Ok(SelectorOutput::Nothing { reason }) => (Vec::new(), None, reason),
        Ok(SelectorOutput::Items { items, cursor }) => (items, cursor, None),
    };
    take(
        pass,
        claimant,
        candidates,
        Cursor {
            read: cursor,
            next: next_cursor,
        },
        reason,
    )
}

struct Cursor {
    read: Option<Value>,
    next: Option<Value>,
}

fn take(
    pass: &SelectionPass,
    claimant: &Claimant,
    candidates: Vec<Candidate>,
    cursor: Cursor,
    reason: Option<String>,
) -> Result<Claim, String> {
    let writer = pass.store.writer(pass.automation)?;
    if !still_active(pass)? {
        return Ok(Claim::Nothing("the run ended".into()));
    }
    let runs = other_runs(pass)?;
    if pool_is_full(&runs, pass.policy.active_pool) {
        return Ok(Claim::Nothing(ACTIVE_FULL.into()));
    }
    let (items, skipped) = choose(candidates, &runs, pass.policy, u64::MAX);
    let leaves_some_for_later = items.len() > 1;
    let defined = items.into_iter().next().map(|item| DefinedItem {
        id: item.id,
        version: item.version,
        title: item.title,
        data: item.data,
    });
    if let Some(defined) = &defined {
        let event = RunEvent::ItemDefined {
            item: ROUTINE_ITEM.into(),
            step: claimant.step.into(),
            attempt: claimant.attempt,
            defined: defined.clone(),
        };
        writer.append(pass.run_id, &event)?;
    }
    if !claimant.test {
        let mut state = pass.store.state(pass.automation)?;
        let moves_on = cursor.next.is_some() && !leaves_some_for_later;
        if moves_on && state.cursor == cursor.read {
            state.cursor = cursor.next;
        }
        let queue_is_done = defined.is_none() && works_on_nothing(&runs);
        if pass.policy.complete_when_empty && state.enabled && queue_is_done {
            pause_completed(&mut state);
        }
        writer.save_state(&state)?;
    }
    Ok(match defined {
        Some(defined) => Claim::Item(defined),
        None => Claim::Nothing(reason.unwrap_or_else(|| nothing_new(skipped.len()))),
    })
}

/// Whether the items other runs hold leave a slot of `active_pool` free.
pub fn has_free_slot(store: &RunStore, automation: &str, active_pool: u64) -> Result<bool, String> {
    Ok(!pool_is_full(&history(store, automation)?, active_pool))
}

/// Whether the run has yet to take its item, or to find there is none.
pub fn is_choosing(run: &RunState) -> bool {
    run.items
        .iter()
        .all(|item| item.defined.is_none() && item.status != ItemStatus::Waiting)
}

fn other_runs(pass: &SelectionPass) -> Result<Vec<RunState>, String> {
    let mut runs = history(pass.store, pass.automation)?;
    runs.retain(|run| run.id != pass.run_id);
    Ok(runs)
}

/// Items on a step hold a slot, also those a campaign left in progress when it became a routine.
fn pool_is_full(runs: &[RunState], active_pool: u64) -> bool {
    let holding = active_items(runs)
        .filter_map(Worked::of)
        .filter(|worked| matches!(worked.state.status, ItemStatus::Queued | ItemStatus::Active));
    holding.count() as u64 >= active_pool
}

fn works_on_nothing(runs: &[RunState]) -> bool {
    active_items(runs).filter_map(Worked::of).next().is_none()
}

fn agent_out(reason: SkipReason) -> String {
    let reason = serde_json::to_value(reason).unwrap_or_default();
    format!("no agent to work: {}", reason.as_str().unwrap_or_default())
}

fn nothing_new(candidates: usize) -> String {
    match candidates {
        0 => "the queue is empty".into(),
        1 => "the only item in the queue is done or in progress".into(),
        _ => format!("the {candidates} items in the queue are done or in progress"),
    }
}
