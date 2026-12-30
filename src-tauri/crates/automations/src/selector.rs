//! The selection pass of a campaign run: asks the selector what to work on, keeps the candidates
//! that are new work and fit, and records them as queued items of the run. The caller starts the
//! items, then completes or fails the run; the cursor is stored only when the run completes.
pub mod agent;
pub mod claim;
pub mod github;
pub mod script;
pub mod sources;
#[cfg(test)]
mod tests;

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::scheduler::{is_active, record_failure};
use super::store::events::{
    awaits_slot, EffectStatus, FailureReason, ItemState, ItemStatus, RunEvent, RunOutcome,
    RunSource, RunState, RunStatus, SkipReason, ROUTINE_ITEM,
};
use super::store::{Actor, AutomationState, PauseReason, RunStore, Toggle};
use wtm_base::service::{ServiceError, ServiceFailure};

const MAX_ITEM_ID_CHARS: usize = 200;
const MAX_ITEM_DATA_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SelectorInput {
    pub free: u64,
    pub active: Vec<ActiveItem>,
    pub busy_files: Vec<String>,
    pub cursor: Option<Value>,
    pub run: RunContext,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActiveItem {
    pub id: String,
    pub version: String,
    pub status: ItemStatus,
    pub phase: Option<String>,
    pub data: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunContext {
    pub id: String,
    pub source: Option<RunSource>,
    pub scheduled_for: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectorOutput {
    /// The selector's agent is out of service: the pass is skipped, not failed.
    AgentOut(SkipReason),
    Nothing {
        reason: Option<String>,
    },
    Items {
        items: Vec<Candidate>,
        cursor: Option<Value>,
    },
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub data: Map<String, Value>,
}

pub trait Selector {
    fn select(&self, input: &SelectorInput) -> Result<SelectorOutput, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPullRequest {
    pub url: String,
    pub files: Vec<String>,
}

/// GitHub, asked which of the automation's PRs are still open.
pub trait OpenPullRequests: Send + Sync {
    /// The PRs among `urls` that are open, with the files each touches.
    fn open(&self, urls: &[String]) -> Result<Vec<OpenPullRequest>, ServiceError>;
}

pub struct SelectionPolicy {
    /// `pools.active`: items holding capacity (queued or active) across the automation.
    pub active_pool: u64,
    /// `pools.open_prs`: open PRs the automation's items created.
    pub open_prs: u64,
    pub max_new_items: Option<u64>,
    pub exclusive_on: Vec<String>,
    /// `completion.selector_empty`.
    pub complete_when_empty: bool,
}

pub struct SelectionPass<'a> {
    pub store: &'a RunStore,
    pub automation: &'a str,
    pub run_id: &'a str,
    pub policy: &'a SelectionPolicy,
}

#[derive(Debug, PartialEq)]
pub enum Selection {
    /// The run ended without new items, also when the owner canceled it while the selector ran.
    Completed,
    /// The run failed with `selector_failed`.
    Failed(String),
    /// The new items are queued in the run log: start them, then `complete` or `fail` the run.
    Dispatch(Dispatch),
}

#[derive(Debug, PartialEq)]
pub struct Dispatch {
    pub items: Vec<Candidate>,
    pub cursor: Option<Value>,
}

pub fn select(
    pass: &SelectionPass,
    selector: &dyn Selector,
    pull_requests: &dyn OpenPullRequests,
) -> Result<Selection, String> {
    let runs = history(pass.store, pass.automation)?;
    let run = pass.store.run(pass.automation, pass.run_id)?;
    let cursor = pass.store.state(pass.automation)?.cursor;
    let mut free = free_slots(&runs, pass.policy.active_pool);
    let open = pull_requests.open(&created_pull_requests(&runs));
    let counts_as_failure = !open.as_ref().is_err_and(is_temporary);
    let output = open.map_err(String::from).and_then(|open| {
        free = free.min(pass.policy.open_prs.saturating_sub(open.len() as u64));
        selector.select(&selector_input(&runs, &run, free, open, cursor))
    });
    if !still_active(pass)? {
        return Ok(Selection::Completed);
    }
    let (candidates, cursor) = match output {
        Err(error) => {
            log::warn!("Selector of {} failed: {error}", pass.automation);
            let failed = RunEvent::SelectorFailed {
                message: error.clone(),
            };
            pass.store
                .writer(pass.automation)?
                .append(pass.run_id, &failed)?;
            if counts_as_failure {
                fail(pass, FailureReason::SelectorFailed)?;
            } else {
                end_failed(pass, FailureReason::SelectorFailed)?;
            }
            return Ok(Selection::Failed(error));
        }
        Ok(SelectorOutput::AgentOut(reason)) => {
            let skipped = RunEvent::Skipped {
                reason,
                missed: None,
                queued: false,
            };
            let writer = pass.store.writer(pass.automation)?;
            writer.append(pass.run_id, &skipped)?;
            return Ok(Selection::Completed);
        }
        Ok(SelectorOutput::Nothing { .. }) => (Vec::new(), None),
        Ok(SelectorOutput::Items { items, cursor }) => (items, cursor),
    };
    let (items, skipped) = choose(candidates, &runs, pass.policy, free);
    record_selection(pass, &items, skipped)?;
    let dispatch = Dispatch { items, cursor };
    if dispatch.items.is_empty() {
        complete(pass, dispatch)?;
        return Ok(Selection::Completed);
    }
    Ok(Selection::Dispatch(dispatch))
}

fn still_active(pass: &SelectionPass) -> Result<bool, String> {
    let run = pass.store.run(pass.automation, pass.run_id)?;
    Ok(is_active(run.status))
}

fn selector_input(
    runs: &[RunState],
    run: &RunState,
    free: u64,
    open: Vec<OpenPullRequest>,
    cursor: Option<Value>,
) -> SelectorInput {
    let mut busy_files: Vec<String> = open.into_iter().flat_map(|pr| pr.files).collect();
    busy_files.sort_unstable();
    busy_files.dedup();
    let active = active_items(runs).filter_map(Worked::of);
    SelectorInput {
        free,
        active: active
            .map(|worked| ActiveItem {
                id: worked.id.clone(),
                version: worked.version.clone(),
                status: worked.state.status,
                phase: worked.state.phase.clone(),
                data: worked.data.clone(),
            })
            .collect(),
        busy_files,
        cursor,
        run: run_context(run),
    }
}

/// Ends the run once its new items started: stores the cursor, and completes the campaign when
/// the selector found nothing new and no item is left.
pub fn complete(pass: &SelectionPass, dispatch: Dispatch) -> Result<(), String> {
    let outcome = if dispatch.items.is_empty() {
        RunOutcome::Noop
    } else {
        RunOutcome::Dispatched
    };
    let writer = pass.store.writer(pass.automation)?;
    writer.append(pass.run_id, &RunEvent::Completed { outcome })?;
    if is_test(pass)? {
        return Ok(());
    }
    let mut state = pass.store.state(pass.automation)?;
    state.consecutive_failures = 0;
    if dispatch.cursor.is_some() {
        state.cursor = dispatch.cursor;
    }
    let runs = history(pass.store, pass.automation)?;
    if pass.policy.complete_when_empty
        && dispatch.items.is_empty()
        && active_items(&runs).next().is_none()
    {
        pause_completed(&mut state);
    }
    writer.save_state(&state)
}

fn pause_completed(state: &mut AutomationState) {
    state.enabled = false;
    state.pause_reason = Some(PauseReason::Completed);
    let reason = "completed its runs".to_string();
    state.last_toggle = Some(Toggle::now(false, Actor::Auto, Some(reason)));
}

/// Fails the run and leaves the cursor as it was; the run's items become selectable again.
pub fn fail(pass: &SelectionPass, reason: FailureReason) -> Result<(), String> {
    end_failed(pass, reason)?;
    if is_test(pass)? {
        return Ok(());
    }
    let mut state = pass.store.state(pass.automation)?;
    record_failure(&mut state);
    pass.store.writer(pass.automation)?.save_state(&state)
}

/// Fails the run without counting towards the automatic pause.
fn end_failed(pass: &SelectionPass, reason: FailureReason) -> Result<(), String> {
    let writer = pass.store.writer(pass.automation)?;
    writer.append(pass.run_id, &RunEvent::Failed { reason })
}

/// A GitHub failure that may pass by itself: the next selection asks again, and the automation
/// does not pause over it.
fn is_temporary(error: &ServiceError) -> bool {
    matches!(
        error.failure,
        ServiceFailure::Transient | ServiceFailure::RateLimited
    )
}

fn record_selection(
    pass: &SelectionPass,
    items: &[Candidate],
    skipped: Vec<(Candidate, SkipReason)>,
) -> Result<(), String> {
    let writer = pass.store.writer(pass.automation)?;
    writer.append(pass.run_id, &RunEvent::Started)?;
    for (candidate, reason) in skipped {
        let event = RunEvent::CandidateSkipped {
            item: candidate.id,
            version: candidate.version,
            reason,
        };
        writer.append(pass.run_id, &event)?;
    }
    for item in items {
        let event = RunEvent::ItemCreated {
            item: item.id.clone(),
            version: item.version.clone(),
            title: item.title.clone(),
            data: item.data.clone(),
        };
        writer.append(pass.run_id, &event)?;
    }
    Ok(())
}

fn is_test(pass: &SelectionPass) -> Result<bool, String> {
    Ok(is_test_run(&pass.store.run(pass.automation, pass.run_id)?))
}

/// Keeps candidates in the selector's order: new `id` + `version` pairs whose id is not already
/// active and whose `exclusive_on` values no active or kept item holds, up to the free capacity.
fn choose(
    candidates: Vec<Candidate>,
    runs: &[RunState],
    policy: &SelectionPolicy,
    free: u64,
) -> (Vec<Candidate>, Vec<(Candidate, SkipReason)>) {
    let limit = free.min(policy.max_new_items.unwrap_or(u64::MAX));
    let mut handled: HashSet<(String, String)> = released_items(runs)
        .filter(|item| item.status != ItemStatus::Failed)
        .filter_map(Worked::of)
        .map(|worked| (worked.id.clone(), worked.version.clone()))
        .collect();
    let active: Vec<Worked> = active_items(runs).filter_map(Worked::of).collect();
    let mut busy_ids: HashSet<String> = active.iter().map(|worked| worked.id.clone()).collect();
    let mut held: HashSet<String> = active
        .iter()
        .flat_map(|worked| exclusive_values(worked.data, &policy.exclusive_on))
        .collect();
    let mut kept = Vec::new();
    let mut skipped = Vec::new();
    for candidate in candidates {
        let values = exclusive_values(&candidate.data, &policy.exclusive_on);
        let pair = (candidate.id.clone(), candidate.version.clone());
        let reason = if handled.contains(&pair) {
            Some(SkipReason::Deduped)
        } else if kept.len() as u64 >= limit
            || busy_ids.contains(&candidate.id)
            || values.iter().any(|value| held.contains(value))
        {
            Some(SkipReason::Capped)
        } else {
            None
        };
        match reason {
            Some(reason) => skipped.push((candidate, reason)),
            None => {
                handled.insert(pair);
                busy_ids.insert(candidate.id.clone());
                held.extend(values);
                kept.push(candidate);
            }
        }
    }
    (kept, skipped)
}

/// The item a run works on: a campaign's own, or the one a routine's step defined.
struct Worked<'a> {
    id: &'a String,
    version: &'a String,
    data: &'a Map<String, Value>,
    state: &'a ItemState,
}

impl<'a> Worked<'a> {
    /// `None` for a routine's item no step has defined.
    fn of(state: &'a ItemState) -> Option<Self> {
        let (id, version, data) = match &state.defined {
            Some(defined) => (&defined.id, &defined.version, &defined.data),
            None if state.id == ROUTINE_ITEM => return None,
            None => (&state.id, &state.version, &state.data),
        };
        Some(Self {
            id,
            version,
            data,
            state,
        })
    }
}

/// The other run that holds what `item` works on, or that took it later and finished it. Between
/// two passes of a campaign the newest item with the id is the one that counts.
pub fn taken_by_another_run(
    store: &RunStore,
    automation: &str,
    run: &RunState,
    item: &ItemState,
) -> Result<Option<String>, String> {
    let worked_id = Worked::of(item).map(|worked| worked.id);
    let mut runs = history(store, automation)?;
    runs.retain(|other| other.id != run.id && (other.is_routine() || run.is_routine()));
    let same =
        |known: &ItemState| Worked::of(known).is_some_and(|known| Some(known.id) == worked_id);
    let holds = |run: &RunState| active_items(std::slice::from_ref(run)).any(same);
    let finished = |other: &RunState| {
        let completed = |known: &&ItemState| known.status == ItemStatus::Completed;
        other.id > run.id && other.items.iter().filter(completed).any(same)
    };
    let taken = runs.iter().find(|other| holds(other) || finished(other));
    Ok(taken.map(|other| other.id.clone()))
}

/// `key=value` for every value of each `exclusive_on` key; list values count element by element.
fn exclusive_values(data: &Map<String, Value>, keys: &[String]) -> Vec<String> {
    keys.iter()
        .filter_map(|key| Some((key, data.get(key)?)))
        .flat_map(|(key, value)| match value {
            Value::Array(values) => values
                .iter()
                .map(|value| format!("{key}={value}"))
                .collect(),
            Value::Null => Vec::new(),
            value => vec![format!("{key}={value}")],
        })
        .collect()
}

/// The automation's real runs: test runs leave its state intact, so their items neither dedupe
/// nor hold capacity, ids or `exclusive_on` values.
fn history(store: &RunStore, automation: &str) -> Result<Vec<RunState>, String> {
    let mut ids = store.run_ids(automation)?;
    ids.sort_unstable();
    let mut runs = Vec::new();
    for id in ids {
        let run = store.run(automation, &id)?;
        if !is_test_run(&run) {
            runs.push(run);
        }
    }
    Ok(runs)
}

fn is_test_run(run: &RunState) -> bool {
    run.trigger.as_ref().is_some_and(|trigger| trigger.test)
}

/// Items of runs that did not fail: a failed run releases its items for the next selection.
fn released_items(runs: &[RunState]) -> impl Iterator<Item = &ItemState> {
    released_items_by_run(runs).map(|(_, item)| item)
}

fn released_items_by_run(runs: &[RunState]) -> impl Iterator<Item = (&str, &ItemState)> {
    runs.iter()
        .filter(|run| run.status != RunStatus::Failed)
        .flat_map(|run| run.items.iter().map(|item| (run.id.as_str(), item)))
}

fn active_items(runs: &[RunState]) -> impl Iterator<Item = &ItemState> {
    released_items(runs).filter(|item| !item.status.is_terminal())
}

/// PRs a `github.pr_create` effect opened or reused, oldest first.
fn created_pull_requests(runs: &[RunState]) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    let effects = runs
        .iter()
        .flat_map(|run| &run.items)
        .flat_map(|item| &item.steps)
        .flat_map(|attempt| &attempt.effects);
    for effect in effects {
        let opened = effect.effect == "github.pr_create"
            && matches!(
                effect.status,
                EffectStatus::Executed | EffectStatus::Reconciled
            );
        match &effect.reference {
            Some(url) if opened && !urls.contains(url) => urls.push(url.clone()),
            _ => {}
        }
    }
    urls
}

/// Whether the automation's items leave a slot of `active_pool` free.
pub fn has_free_slot(store: &RunStore, automation: &str, active_pool: u64) -> Result<bool, String> {
    Ok(free_slots(&history(store, automation)?, active_pool) > 0)
}

/// Items in `queued` or `active` hold a slot; waiting and resting items free theirs.
fn free_slots(runs: &[RunState], active_pool: u64) -> u64 {
    let holding = active_items(runs).filter(|item| holds_slot(item)).count() as u64;
    active_pool.saturating_sub(holding)
}

/// A routine's item holds none: its runs are bounded by `concurrency`.
fn holds_slot(item: &ItemState) -> bool {
    item.id != ROUTINE_ITEM && matches!(item.status, ItemStatus::Queued | ItemStatus::Active)
}

/// The items awaiting a slot that the items going on leave room for, as `(run, item)`, oldest run
/// first.
pub fn items_due_a_slot(
    store: &RunStore,
    automation: &str,
    active_pool: u64,
) -> Result<Vec<(String, String)>, String> {
    let runs = history(store, automation)?;
    let going_on = active_items(&runs)
        .filter(|item| holds_slot(item) && !awaits_slot(item))
        .count() as u64;
    let free = active_pool.saturating_sub(going_on) as usize;
    let awaiting = released_items_by_run(&runs)
        .filter(|(_, item)| awaits_slot(item))
        .map(|(run_id, item)| (run_id.to_string(), item.id.clone()));
    Ok(awaiting.take(free).collect())
}

fn run_context(run: &RunState) -> RunContext {
    RunContext {
        id: run.id.clone(),
        source: run.trigger.as_ref().map(|trigger| trigger.source),
        scheduled_for: run
            .trigger
            .as_ref()
            .and_then(|trigger| trigger.scheduled_for.clone()),
    }
}

/// Parses the selector's stdout.
pub fn parse_output(stdout: &[u8]) -> Result<SelectorOutput, String> {
    let output: Map<String, Value> =
        serde_json::from_slice(stdout).map_err(|e| format!("selector output: {e}"))?;
    if let Some(run) = output.get("run") {
        if run != &Value::Bool(false) {
            return Err("selector output: `run` must be false".into());
        }
        let reason = output.get("reason").and_then(Value::as_str);
        return Ok(SelectorOutput::Nothing {
            reason: reason.map(str::to_string),
        });
    }
    let items = output
        .get("items")
        .ok_or("selector output: expected `items` or `run: false`")?;
    let items: Vec<Candidate> =
        serde_json::from_value(items.clone()).map_err(|e| format!("selector items: {e}"))?;
    for item in &items {
        check_candidate(item)?;
    }
    Ok(SelectorOutput::Items {
        items,
        cursor: output.get("cursor").cloned(),
    })
}

fn check_candidate(item: &Candidate) -> Result<(), String> {
    if item.id == ROUTINE_ITEM {
        return Err(format!("selector item id is reserved: {ROUTINE_ITEM}"));
    }
    item_problem(&item.id, &item.version, &item.data)
        .map_or(Ok(()), |problem| Err(format!("selector {problem}")))
}

/// Why an item's id, version or data cannot be an item's, if they cannot.
pub fn item_problem(id: &str, version: &str, data: &Map<String, Value>) -> Option<String> {
    let valid_id = !id.is_empty()
        && id.chars().count() <= MAX_ITEM_ID_CHARS
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/@-".contains(c));
    if !valid_id {
        return Some(format!("item id is invalid: {id:?}"));
    }
    if version.is_empty() {
        return Some(format!("item {id} has an empty version"));
    }
    let data_bytes = serde_json::to_vec(data).map_or(usize::MAX, |bytes| bytes.len());
    (data_bytes > MAX_ITEM_DATA_BYTES).then(|| format!("item {id} data exceeds 64 KiB"))
}
