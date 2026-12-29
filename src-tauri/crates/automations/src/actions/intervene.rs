//! What the owner does to one item: take it over, hand it back and retry it. Taking over pauses
//! the item at its agent step so the owner continues that conversation in the task's chat;
//! handing it back drives it again from that step, on the definition its run pins even once the
//! file changed, with an optional note for its next agent step; retrying a failed, blocked or
//! taken-over item drives it again from the step it stopped at, or another one, on the current
//! definition or on the one its run started with, with a fresh count of the
//! counter that blocked it. Publish effects already recorded are not executed again: later steps
//! never re-run them and a retried publish step reconciles them. A retried or handed-back campaign
//! item counts toward `pools.active`: while it is full the item stays queued until a slot frees,
//! and takes it before the selector takes new items.

use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime, State};

use super::super::definition::{self, AutomationDefinition, Step, StepKind, StepTask, TaskMode};
use super::super::operator::pass_limits;
use super::super::pipeline::ACTIVE_TIME_BUDGET;
use super::super::routine::{COST_BUDGET, HUMAN_TAKEOVER};
use super::super::scheduler::{is_active, recorded_request, Executor};
use super::super::selector::{has_free_slot, items_due_a_slot, taken_by_another_run};
use super::super::store::events::{ItemState, ItemStatus, RunEvent, RunState};
use super::super::store::{Actor, RunStore};
use super::{archive, blocking, now, operator, run_owner, valid_definition, AutomationEngine};

/// How long taking over a running item waits for its turn to stop.
const TAKEOVER_WAIT: Duration = Duration::from_secs(30);
const TAKEOVER_POLL: Duration = Duration::from_millis(50);

/// The item an action addresses; `item` is needed only when its run has several.
pub struct ItemRef<'a> {
    pub run_id: &'a str,
    pub item: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ItemControl {
    pub automation: String,
    pub run_id: String,
    pub item: String,
    pub status: ItemStatus,
    pub step: Option<String>,
    pub cause: Option<String>,
    /// The item's task: its own in a campaign, the run's in a routine.
    pub task_id: Option<String>,
    /// The conversation of the step's latest agent attempt, to continue in the task's chat.
    pub conversation_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryDefinition {
    Current,
    /// The definition the run started with.
    Original,
}

/// Pauses the item at its agent step for the owner: a running item once its turn stops, waiting
/// at most `wait`; a blocked one at once. Taking over a taken-over item changes nothing.
pub fn take_over(
    store: &RunStore,
    executor: &dyn Executor,
    definition: &AutomationDefinition,
    target: ItemRef,
    wait: Duration,
) -> Result<ItemControl, String> {
    let name = &definition.name;
    let run = store.run(name, target.run_id)?;
    let item = pick(&run, target.item)?;
    if taken_over(item) {
        return Ok(control(name, &run, item));
    }
    let step = item.phase.as_deref().unwrap_or_default();
    if !is_agent_step(definition, step) {
        return Err(format!(
            "Only an agent step can be taken over; item {} is on step {step}",
            item.id
        ));
    }
    if is_taskless_step(definition, step) {
        return Err(format!(
            "Step {step} has no task whose chat could continue its conversation"
        ));
    }
    match item.status {
        ItemStatus::Active => {
            if !executor.take_over(name, &run.id, &item.id) {
                return Err(format!("Item {} is not running in this app", item.id));
            }
            let run = paused(store, name, &run.id, &item.id, wait)?;
            Ok(control(name, &run, pick(&run, Some(&item.id))?))
        }
        ItemStatus::Blocked => {
            let pause = RunEvent::ItemStatus {
                item: item.id.clone(),
                status: ItemStatus::Paused,
                phase: item.phase.clone(),
                stage: item.stage.clone(),
                cause: Some(HUMAN_TAKEOVER.into()),
                counter: None,
            };
            store.writer(name)?.append(&run.id, &pause)?;
            reloaded(store, name, &run.id, &item.id)
        }
        status => Err(format!(
            "Item {} is {}; only a running or blocked item can be taken over",
            item.id,
            status_name(status)
        )),
    }
}

/// Drives a taken-over item again from the step it was taken over at, on `definition`, the one its
/// run pins, once a campaign has a free slot for it; the next agent step reads `note`.
pub fn hand_back(
    store: &RunStore,
    executor: &dyn Executor,
    definition: &AutomationDefinition,
    target: ItemRef,
    note: Option<String>,
    by: Actor,
    now: Timestamp,
) -> Result<ItemControl, String> {
    let name = &definition.name;
    let run = store.run(name, target.run_id)?;
    let item = pick(&run, target.item)?;
    if !taken_over(item) {
        return Err(format!("Item {} is not taken over", item.id));
    }
    still_has_its_step(definition, item)?;
    let routine = run.is_routine();
    still_stopping(executor, &run, routine)?;
    keep(store, definition)?;
    let note = note
        .map(|note| note.trim().to_string())
        .filter(|note| !note.is_empty());
    let writer = store.writer(name)?;
    let reopen = || writer.append(&run.id, &RunEvent::Reopened);
    routine.then(reopen).transpose()?;
    let awaiting_slot = awaits_a_slot(store, definition, &run)?;
    let handed_back = RunEvent::ItemHandedBack {
        item: item.id.clone(),
        note,
        by,
        awaiting_slot,
    };
    writer.append(&run.id, &handed_back)?;
    drop(writer);
    go_on_unless_awaiting(store, executor, name, &run.id, &item.id, awaiting_slot, now)
}

/// Drives a failed, blocked or taken-over item again from the step it stopped at, or from `from`,
/// on `chosen`, which the run pins from then on. The exhausted counter, active time or cost budget
/// that blocked it starts again, and so does the cost budget of a taken-over item, as when it is
/// handed back.
pub fn retry(
    store: &RunStore,
    executor: &dyn Executor,
    chosen: &AutomationDefinition,
    target: ItemRef,
    from: Option<&str>,
    by: Actor,
    now: Timestamp,
) -> Result<ItemControl, String> {
    let name = &chosen.name;
    let run = store.run(name, target.run_id)?;
    let item = pick(&run, target.item)?;
    let routine = run.is_routine();
    let taskless_routine = routine && chosen.target.task == TaskMode::None;
    if !retriable(&run, item, taskless_routine) {
        return Err(format!(
            "Item {} is {}; only a failed, blocked or taken-over item can be retried",
            item.id,
            status_name(item.status)
        ));
    }
    still_stopping(executor, &run, routine)?;
    if !routine {
        newest(store, name, &run, item)?;
    }
    let step = retry_step(chosen, item, from)?;
    if !routine {
        keeps_its_item(chosen, item, &step)?;
    }
    if run.pinned_hash() != Some(chosen.hash.as_str()) && others_open(&run, item) {
        let way_out = if taken_over(item) {
            format!("hand item {} back instead", item.id)
        } else {
            format!("retry item {} on it instead", item.id)
        };
        return Err(format!(
            "Other items of run {} are still going on its definition; {way_out}",
            run.id
        ));
    }
    keep(store, chosen)?;
    let writer = store.writer(name)?;
    if goes_on_with_queued_item(chosen, &run, &step) {
        still_free(store, name, &run, item)?;
    }
    if routine && !is_active(run.status) {
        writer.append(&run.id, &RunEvent::Reopened)?;
    }
    let awaiting_slot = awaits_a_slot(store, chosen, &run)?;
    let retried = RunEvent::ItemRetried {
        item: item.id.clone(),
        step,
        definition_hash: chosen.hash.clone(),
        by,
        reset_counter: exhausted_counter(item),
        reset_active_time: blocked_by(item, ACTIVE_TIME_BUDGET),
        reset_cost: blocked_by(item, COST_BUDGET) || taken_over(item),
        awaiting_slot,
    };
    writer.append(&run.id, &retried)?;
    drop(writer);
    go_on_unless_awaiting(store, executor, name, &run.id, &item.id, awaiting_slot, now)
}

/// Whether an item of a campaign's run going on now would take its `pools.active` over its max;
/// routine and Test run items always go on.
fn awaits_a_slot(
    store: &RunStore,
    definition: &AutomationDefinition,
    run: &RunState,
) -> Result<bool, String> {
    if definition.selector.is_none() || is_test(run) {
        return Ok(false);
    }
    let max_active = max_active(store, definition)?;
    Ok(!has_free_slot(store, &definition.name, max_active)?)
}

fn go_on_unless_awaiting(
    store: &RunStore,
    executor: &dyn Executor,
    name: &str,
    run_id: &str,
    item: &str,
    awaiting_slot: bool,
    now: Timestamp,
) -> Result<ItemControl, String> {
    if awaiting_slot {
        return reloaded(store, name, run_id, item);
    }
    drive_again(store, executor, name, run_id, item, now)
}

/// Drives the campaign's retried and handed-back items awaiting a slot, oldest run first, as far
/// as the items going on leave slots of `pools.active` free.
pub fn start_items_due_a_slot(
    store: &RunStore,
    executor: &dyn Executor,
    definition: &AutomationDefinition,
    now: Timestamp,
) -> Result<(), String> {
    let name = &definition.name;
    let writer = store.writer(name)?;
    let due = items_due_a_slot(store, name, max_active(store, definition)?)?;
    for (run_id, item) in &due {
        let taken = RunEvent::ItemSlotTaken { item: item.clone() };
        writer.append(run_id, &taken)?;
    }
    drop(writer);
    for (run_id, item) in due {
        drive_again(store, executor, name, &run_id, &item, now)?;
    }
    Ok(())
}

fn max_active(store: &RunStore, campaign: &AutomationDefinition) -> Result<u64, String> {
    let state = store.state(&campaign.name)?;
    Ok(pass_limits(campaign, &state, false).max_active)
}

fn is_test(run: &RunState) -> bool {
    run.trigger.as_ref().is_some_and(|trigger| trigger.test)
}

/// The definition a retry goes on with: the current one, or the one the run started with, from
/// the file while it still has that hash or else from the text the run kept.
pub fn retry_definition(
    store: &RunStore,
    current: Option<AutomationDefinition>,
    name: &str,
    run_id: &str,
    choice: RetryDefinition,
    kept: impl FnOnce(&str) -> Option<AutomationDefinition>,
) -> Result<AutomationDefinition, String> {
    let invalid = || format!("{name} has definition errors; fix them first");
    if choice == RetryDefinition::Current {
        return current.ok_or_else(invalid);
    }
    let run = store.run(name, run_id)?;
    let original = run.trigger.and_then(|trigger| trigger.definition_hash);
    let original = original.ok_or_else(|| format!("Run {run_id} did not record its definition"))?;
    current_or_kept(store, current, name, &original, kept)?
        .ok_or_else(|| format!("The definition run {run_id} started with was not kept"))
}

/// The definition a handed-back item goes on with: the one its run pins.
pub fn hand_back_definition(
    store: &RunStore,
    current: Option<AutomationDefinition>,
    name: &str,
    run_id: &str,
    kept: impl FnOnce(&str) -> Option<AutomationDefinition>,
) -> Result<AutomationDefinition, String> {
    let run = store.run(name, run_id)?;
    let pinned = run
        .pinned_hash()
        .ok_or_else(|| format!("Run {run_id} did not record its definition"))?;
    current_or_kept(store, current, name, pinned, kept)?.ok_or_else(|| {
        format!(
            "{name} changed and the definition run {run_id} goes on with was not kept; retry the \
             item on the current definition instead"
        )
    })
}

fn current_or_kept(
    store: &RunStore,
    current: Option<AutomationDefinition>,
    name: &str,
    hash: &str,
    kept: impl FnOnce(&str) -> Option<AutomationDefinition>,
) -> Result<Option<AutomationDefinition>, String> {
    if let Some(current) = current.filter(|current| current.hash == hash) {
        return Ok(Some(current));
    }
    let text = store.kept_definition(name, hash)?;
    Ok(text.and_then(|text| kept(&text)))
}

fn pick<'a>(run: &'a RunState, item: Option<&str>) -> Result<&'a ItemState, String> {
    match (item, run.items.as_slice()) {
        (Some(id), items) => items
            .iter()
            .find(|state| state.id == id)
            .ok_or_else(|| format!("Run {} has no item {id}", run.id)),
        (None, [only]) => Ok(only),
        (None, []) => Err(format!("Run {} has no items", run.id)),
        (None, _) => Err(format!("Run {} has several items; name the item", run.id)),
    }
}

pub(crate) fn taken_over(item: &ItemState) -> bool {
    item.status == ItemStatus::Paused && item.cause.as_deref() == Some(HUMAN_TAKEOVER)
}

fn is_agent_step(definition: &AutomationDefinition, step: &str) -> bool {
    definition
        .steps
        .iter()
        .any(|candidate| candidate.id == step && matches!(candidate.kind, StepKind::Agent(_)))
}

fn is_taskless_step(definition: &AutomationDefinition, step: &str) -> bool {
    definition
        .steps
        .iter()
        .any(|candidate| candidate.id == step && candidate.task == StepTask::None)
}

/// Failed, blocked and taken-over items, and those a routine's failed run left open, as on its
/// deadline: a routine whose target has a task left them open once it had its task.
fn retriable(run: &RunState, item: &ItemState, taskless_routine: bool) -> bool {
    match item.status {
        ItemStatus::Failed | ItemStatus::Blocked => true,
        ItemStatus::Queued | ItemStatus::Active | ItemStatus::Waiting => {
            !is_active(run.status) && (run.task_id.is_some() || taskless_routine)
        }
        _ => taken_over(item),
    }
}

/// A routine's run thread still finishing what it stopped cannot be driven again yet.
fn still_stopping(executor: &dyn Executor, run: &RunState, routine: bool) -> Result<(), String> {
    if routine && executor.owns(&run.id) {
        return Err(format!("Run {} is still stopping; try again", run.id));
    }
    Ok(())
}

/// A later selection may have taken the item's id again; only its newest item is retried. A
/// routine's runs are each their own item, so newer runs never block an older one.
fn newest(store: &RunStore, name: &str, run: &RunState, item: &ItemState) -> Result<(), String> {
    let test = is_test(run);
    let latest = store.latest_items(name)?;
    match latest
        .iter()
        .find(|known| known.test == test && known.item.id == item.id)
    {
        Some(known) if known.run_id != run.id => Err(format!(
            "Run {} has a newer item {}; retry that one",
            known.run_id, item.id
        )),
        _ => Ok(()),
    }
}

/// Whether the retried item is one the automation's runs take from the same queue: a campaign's, or
/// a routine's that does not go through its `select` step again.
fn goes_on_with_queued_item(chosen: &AutomationDefinition, run: &RunState, step: &str) -> bool {
    let after_selecting = || {
        let steps = chosen.steps.iter().take_while(|known| known.id != step);
        steps
            .into_iter()
            .any(|known| matches!(known.kind, StepKind::Select(_)))
    };
    !is_test(run) && (!run.is_routine() || after_selecting())
}

fn still_free(
    store: &RunStore,
    name: &str,
    run: &RunState,
    item: &ItemState,
) -> Result<(), String> {
    let Some(taker) = taken_by_another_run(store, name, run, item)? else {
        return Ok(());
    };
    let worked = item
        .defined
        .as_ref()
        .map_or(&item.id, |defined| &defined.id);
    Err(format!(
        "Run {taker} took item {worked} since; go on with that one"
    ))
}

/// `from`, else the step the item stopped at, or the first one for an item that never started a
/// step.
fn retry_step(
    chosen: &AutomationDefinition,
    item: &ItemState,
    from: Option<&str>,
) -> Result<String, String> {
    let wanted = from.or(item.phase.as_deref());
    let step = match wanted {
        Some(wanted) => chosen.steps.iter().find(|step| step.id == wanted),
        None => chosen.steps.first(),
    };
    let missing = || {
        format!(
            "The chosen definition has no step {}",
            wanted.unwrap_or_default()
        )
    };
    step.map(|step| step.id.clone()).ok_or_else(missing)
}

/// A retry of another item of the run may have pinned a definition without the step.
fn still_has_its_step(definition: &AutomationDefinition, item: &ItemState) -> Result<(), String> {
    let step = item.phase.as_deref().unwrap_or_default();
    if definition.steps.iter().any(|known| known.id == step) {
        return Ok(());
    }
    Err(format!(
        "The definition its run goes on with has no step {step}; retry item {} from another step \
         with `wtm automation retry --from <step>` instead",
        item.id
    ))
}

/// Keeps the definition's text for the run to go on with once the file changes.
fn keep(store: &RunStore, definition: &AutomationDefinition) -> Result<(), String> {
    match definition::source_text(definition) {
        Some(text) => store.keep_definition(&definition.name, &definition.hash, &text),
        None => Ok(()),
    }
}

/// A campaign's item goes on as itself: a routine's step that defines the item would swap it.
fn keeps_its_item(
    chosen: &AutomationDefinition,
    item: &ItemState,
    step: &str,
) -> Result<(), String> {
    let defines = |candidate: &&Step| candidate.id == step && candidate.defines_item;
    match chosen.steps.iter().find(defines) {
        Some(_) => Err(format!(
            "Step {step} would choose another item in place of {}; retry it from a later step",
            item.id
        )),
        None => Ok(()),
    }
}

/// The goto counter a blocked item exhausted, such as `budget:repair_rounds`, which is its cause.
fn exhausted_counter(item: &ItemState) -> Option<String> {
    let cause = item.cause.as_ref()?;
    (item.status == ItemStatus::Blocked && item.counters.contains_key(cause)).then(|| cause.clone())
}

pub(crate) fn blocked_by(item: &ItemState, cause: &str) -> bool {
    item.status == ItemStatus::Blocked && item.cause.as_deref() == Some(cause)
}

const OPEN: [ItemStatus; 3] = [ItemStatus::Queued, ItemStatus::Active, ItemStatus::Waiting];

fn others_open(run: &RunState, item: &ItemState) -> bool {
    let open = |other: &ItemState| other.id != item.id && OPEN.contains(&other.status);
    run.items.iter().any(open)
}

fn drive_again(
    store: &RunStore,
    executor: &dyn Executor,
    name: &str,
    run_id: &str,
    item: &str,
    now: Timestamp,
) -> Result<ItemControl, String> {
    let run = store.run(name, run_id)?;
    let mut request = recorded_request(name, &run).ok_or("The run has no trigger")?;
    request.fired_at = now;
    executor.drive_again(request, vec![item.to_string()]);
    reloaded(store, name, run_id, item)
}

/// Waits for the item to stop running, at most `wait`, and returns its run as it is then.
fn paused(
    store: &RunStore,
    name: &str,
    run_id: &str,
    item: &str,
    wait: Duration,
) -> Result<RunState, String> {
    let deadline = Instant::now() + wait;
    loop {
        let run = store.run(name, run_id)?;
        let running = pick(&run, Some(item))?.status == ItemStatus::Active;
        if !running || Instant::now() >= deadline {
            return Ok(run);
        }
        thread::sleep(TAKEOVER_POLL);
    }
}

fn reloaded(store: &RunStore, name: &str, run_id: &str, item: &str) -> Result<ItemControl, String> {
    let run = store.run(name, run_id)?;
    Ok(control(name, &run, pick(&run, Some(item))?))
}

fn control(name: &str, run: &RunState, item: &ItemState) -> ItemControl {
    let conversation_id = item
        .steps
        .iter()
        .rev()
        .filter(|attempt| item.phase.as_ref() == Some(&attempt.step))
        .find_map(|attempt| attempt.conversation_id.clone());
    ItemControl {
        automation: name.to_string(),
        run_id: run.id.clone(),
        item: item.id.clone(),
        status: item.status,
        step: item.phase.clone(),
        cause: item.cause.clone(),
        task_id: item.task_id.clone().or_else(|| run.task_id.clone()),
        conversation_id,
    }
}

fn status_name(status: ItemStatus) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|value| value.as_str().map(String::from))
        .unwrap_or_default()
}

/// An item of a run; without `name`, the automation is the one that has the run.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemRequest {
    name: Option<String>,
    run_id: String,
    item: Option<String>,
    by: Actor,
}

impl ItemRequest {
    fn target(&self) -> ItemRef<'_> {
        ItemRef {
            run_id: &self.run_id,
            item: self.item.as_deref(),
        }
    }

    fn automation<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        store: &RunStore,
    ) -> Result<String, String> {
        match &self.name {
            Some(name) => Ok(name.clone()),
            None => run_owner(store, &definition::load_current(app)?, &self.run_id),
        }
    }
}

#[tauri::command]
pub async fn automation_take_over<R: Runtime>(
    app: AppHandle<R>,
    engine: State<'_, AutomationEngine>,
    target: ItemRequest,
) -> Result<ItemControl, String> {
    operator(target.by)?;
    let executor = engine.0.clone();
    blocking(move || {
        let store = RunStore::of(&app)?;
        let definition = valid_definition(&app, &target.automation(&app, &store)?)?;
        take_over(
            &store,
            executor.as_ref(),
            &definition,
            target.target(),
            TAKEOVER_WAIT,
        )
    })
    .await
}

#[tauri::command]
pub async fn automation_hand_back<R: Runtime>(
    app: AppHandle<R>,
    engine: State<'_, AutomationEngine>,
    target: ItemRequest,
    note: Option<String>,
) -> Result<ItemControl, String> {
    let by = operator(target.by)?;
    let executor = engine.0.clone();
    blocking(move || {
        let store = RunStore::of(&app)?;
        let name = target.automation(&app, &store)?;
        archive::ensure_unarchived(&store, &name)?;
        let current = definition::load_current_named(&app, &name)?.definition;
        let kept = |text: &str| definition::load_kept(&app, &name, text);
        let definition = hand_back_definition(&store, current, &name, &target.run_id, kept)?;
        hand_back(
            &store,
            executor.as_ref(),
            &definition,
            target.target(),
            note,
            by,
            now(),
        )
    })
    .await
}

#[tauri::command]
pub async fn automation_retry<R: Runtime>(
    app: AppHandle<R>,
    engine: State<'_, AutomationEngine>,
    target: ItemRequest,
    definition: RetryDefinition,
    from: Option<String>,
) -> Result<ItemControl, String> {
    let by = operator(target.by)?;
    let executor = engine.0.clone();
    blocking(move || {
        let store = RunStore::of(&app)?;
        let name = target.automation(&app, &store)?;
        archive::ensure_unarchived(&store, &name)?;
        let current = definition::load_current_named(&app, &name)?.definition;
        let kept = |text: &str| definition::load_kept(&app, &name, text);
        let chosen = retry_definition(&store, current, &name, &target.run_id, definition, kept)?;
        retry(
            &store,
            executor.as_ref(),
            &chosen,
            target.target(),
            from.as_deref(),
            by,
            now(),
        )
    })
    .await
}
