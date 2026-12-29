//! Events that fire while the automation has no free slot wait as queued runs. They start oldest
//! first, on the current definition, when a run ends, another event fires or the scheduler ticks.

use jiff::SignedDuration;
use serde_json::json;

use super::*;

/// An event that waited longer is too old to act on.
const MAX_WAIT: SignedDuration = SignedDuration::from_hours(7 * 24);

/// Starts the queued runs that fit in the free slots, oldest first. A paused or archived
/// automation keeps them queued.
pub fn start_queued(
    store: &RunStore,
    executor: &dyn Executor,
    definition: &AutomationDefinition,
    now: Timestamp,
) -> Result<(), String> {
    let name = &definition.name;
    let writer = store.writer(name)?;
    let state = limits::enforce(store, &writer, name, &definition.completion, now)?;
    if !state.enabled || state.archived.is_some() {
        return Ok(());
    }
    let mut started = Vec::new();
    let claimed = claim_queued(store, &writer, definition, &state, now, &mut started);
    drop(writer);
    for (request, payload) in started {
        executor.execute(request, Some(payload));
    }
    claimed
}

/// Claims the queued runs that fit into `started`, which holds those claimed also on an error.
fn claim_queued(
    store: &RunStore,
    writer: &AutomationWriter,
    definition: &AutomationDefinition,
    state: &AutomationState,
    now: Timestamp,
    started: &mut Vec<(RunRequest, Value)>,
) -> Result<(), String> {
    let name = &definition.name;
    let mut active = active_runs(store, name)?;
    for (run, trigger) in queued_runs(store, name)? {
        let payload = payload_of(store, name, &run.id);
        if let Some(reason) = expired(definition, &run, &payload, now) {
            skip_run(writer, &run.id, reason)?;
            continue;
        }
        if event_skip(store, definition, state, &active, &trigger, &payload)?.is_some() {
            continue;
        }
        let claimed = RunEvent::Claimed {
            trigger: RunTrigger {
                definition_hash: Some(definition.hash.clone()),
                ..trigger
            },
            variables: state.changed_variables(),
        };
        writer.append(&run.id, &claimed)?;
        started.push((run_request(definition, run.id.clone(), false, now), payload));
        active.push(store.run(name, &run.id)?);
    }
    Ok(())
}

/// Null when it cannot be read, so that one lost payload never holds back the other events.
fn payload_of(store: &RunStore, name: &str, run_id: &str) -> Value {
    let payload = store.payload(name, run_id).ok().flatten();
    payload.unwrap_or_default()
}

/// Keeps the claimed run of an event queued for a slot, in place of those it makes obsolete.
pub(super) fn enqueue(
    store: &RunStore,
    writer: &AutomationWriter,
    name: &str,
    run_id: &str,
    reason: SkipReason,
    payload: &Value,
) -> Result<(), String> {
    if let Some(subject) = replaceable_subject(payload) {
        for (queued, _) in queued_runs(store, name)? {
            let waiting = payload_of(store, name, &queued.id);
            if replaceable_subject(&waiting).as_ref() == Some(&subject) {
                skip_run(writer, &queued.id, SkipReason::Deduped)?;
            }
        }
    }
    writer.save_payload(run_id, payload)?;
    let queued = RunEvent::Skipped {
        reason,
        missed: None,
        queued: true,
    };
    writer.append(run_id, &queued)
}

/// Why an event may not start a run beside the `active` ones. `concurrency.max_runs` counts those
/// about the same task, pull request or thread when its source has one; the `active` pool counts
/// every run, or in campaigns every item, as a selection pass does.
pub(super) fn event_skip(
    store: &RunStore,
    definition: &AutomationDefinition,
    state: &AutomationState,
    active: &[RunState],
    trigger: &RunTrigger,
    payload: &Value,
) -> Result<Option<SkipReason>, String> {
    let automation = Automation::of(definition, state);
    let about = |run: &RunState, fields: &[&str]| {
        let other = store.payload(&automation.name, &run.id).ok().flatten();
        other.is_some_and(|other| {
            fields
                .iter()
                .all(|field| other.pointer(field) == payload.pointer(field))
        })
    };
    let same_subject = |run: &&RunState| match payload["source"].as_str() {
        Some("app") => {
            let task = run
                .trigger
                .as_ref()
                .and_then(|other| other.task_id.as_ref());
            task == trigger.task_id.as_ref()
        }
        Some("github") => about(run, &["/repo", "/pr/number"]),
        Some("slack") => about(run, &["/concurrencyKey"]),
        _ => true,
    };
    if active.iter().filter(same_subject).count() as u64 >= automation.max_runs {
        return Ok(Some(SkipReason::AlreadyRunning));
    }
    let full = if definition.selector.is_some() {
        let limits = pass_limits(definition, state, false);
        limits.exhausted() || !has_free_slot(store, &definition.name, limits.max_active)?
    } else {
        pool_is_full(&automation, active)
    };
    Ok(full.then_some(SkipReason::Capped))
}

/// What an event tells the latest state of, so a newer one of its type makes it obsolete: the
/// turns of an agent in a task, a task's pull request or the commits pushed to a pull request.
/// Other events each bring something of their own, such as a review or a message.
fn replaceable_subject(payload: &Value) -> Option<Value> {
    let kind = payload["type"].as_str()?;
    let replaceable = match payload["source"].as_str()? {
        "app" => !kind.starts_with("task."),
        "github" => kind == "pr.updated",
        _ => false,
    };
    replaceable.then(|| {
        json!([
            kind,
            payload["task"]["id"],
            payload["agent"]["id"],
            payload["pr"]["repo"],
            payload["repo"],
            payload["pr"]["number"],
        ])
    })
}

/// Why a queued event no longer starts: it waited too long, or the definition stopped listening
/// to events of its type.
fn expired(
    definition: &AutomationDefinition,
    run: &RunState,
    payload: &Value,
    now: Timestamp,
) -> Option<SkipReason> {
    let waited_ms = now.as_millisecond() - run.claimed_at_ms.unwrap_or_default() as i64;
    if SignedDuration::from_millis(waited_ms) > MAX_WAIT {
        return run.skip_reason;
    }
    (!listens(definition, payload)).then_some(SkipReason::Filtered)
}

fn listens(definition: &AutomationDefinition, payload: &Value) -> bool {
    let trigger = &definition.trigger;
    let kinds: Vec<&str> = match payload["source"].as_str() {
        Some("app") => names(&trigger.events, |on| on.kind.name()),
        Some("linear") => names(&trigger.linear_events, |on| on.kind.name()),
        Some("github") => names(&trigger.github_events, |on| on.kind.name()),
        Some("circleci") => names(&trigger.circleci_events, |on| on.kind.name()),
        _ => names(&trigger.slack_events, |on| on.kind.name()),
    };
    kinds.iter().any(|kind| payload["type"] == *kind)
}

fn names<T>(triggers: &[T], name: impl Fn(&T) -> &'static str) -> Vec<&'static str> {
    triggers.iter().map(name).collect()
}

fn queued_runs(store: &RunStore, name: &str) -> Result<Vec<(RunState, RunTrigger)>, String> {
    let mut ids = store.run_ids(name)?;
    ids.sort_unstable();
    Ok(ids
        .iter()
        .filter_map(|id| store.run(name, id).ok())
        .filter(|run| run.status == RunStatus::Queued)
        .filter_map(|run| {
            let trigger = run.trigger.clone()?;
            Some((run, trigger))
        })
        .collect())
}

pub fn has_queued(store: &RunStore, name: &str) -> Result<bool, String> {
    Ok(!queued_runs(store, name)?.is_empty())
}
