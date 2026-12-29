//! The `completion` limits: the automation pauses once `stop_after` passes or `max_runs` runs
//! completed. Every trigger enforces them before it claims a run.

#[cfg(test)]
mod tests;

use jiff::{SignedDuration, Timestamp};

use super::definition::{Completion, StopAfter};
use super::instants::{parse_rfc3339, rfc3339, rfc3339_millis};
use super::store::events::{RunState, RunStatus};
use super::store::{Actor, AutomationState, AutomationWriter, PauseReason, RunStore, Toggle};

/// The automation's state, paused first if it is enabled and reached a limit.
pub(super) fn enforce(
    store: &RunStore,
    writer: &AutomationWriter,
    name: &str,
    completion: &Completion,
    now: Timestamp,
) -> Result<AutomationState, String> {
    let mut state = store.state(name)?;
    if !state.enabled {
        return Ok(state);
    }
    if let Some((pause_reason, reason)) = reached(store, name, completion, &state, now)? {
        state.enabled = false;
        state.pause_reason = Some(pause_reason);
        state.last_toggle = Some(Toggle::now(false, Actor::Auto, Some(reason)));
        writer.save_state(&state)?;
    }
    Ok(state)
}

/// Readies the limits of an automation about to be enabled: once it reached one, its period
/// starts over. An instant that passed stays reached, so it refuses.
pub(super) fn renew(
    store: &RunStore,
    name: &str,
    completion: &Completion,
    state: &mut AutomationState,
    now: Timestamp,
) -> Result<(), String> {
    if let Some(StopAfter::Instant(instant)) = &completion.stop_after {
        if stop_passed(completion, state, now) {
            return Err(format!(
                "{name} stopped at {instant} (completion.stop_after); change that limit to resume it"
            ));
        }
    }
    if period_start(state).is_none() || reached(store, name, completion, state, now)?.is_some() {
        state.limits_since = Some(rfc3339_millis(now));
    }
    Ok(())
}

pub(super) fn stop_passed(
    completion: &Completion,
    state: &AutomationState,
    now: Timestamp,
) -> bool {
    stop_at(completion, state).is_some_and(|stop| now >= stop)
}

fn reached(
    store: &RunStore,
    name: &str,
    completion: &Completion,
    state: &AutomationState,
    now: Timestamp,
) -> Result<Option<(PauseReason, String)>, String> {
    if let Some(stop) = stop_at(completion, state).filter(|stop| now >= *stop) {
        let reason = format!("reached completion.stop_after ({})", rfc3339(stop));
        return Ok(Some((PauseReason::StopAfter, reason)));
    }
    let Some(max_runs) = completion.max_runs else {
        return Ok(None);
    };
    let completed = completed_runs(store, name, period_start(state))?;
    Ok((completed >= max_runs).then(|| {
        let reason = format!("reached completion.max_runs ({max_runs})");
        (PauseReason::Completed, reason)
    }))
}

fn stop_at(completion: &Completion, state: &AutomationState) -> Option<Timestamp> {
    match completion.stop_after.as_ref()? {
        StopAfter::Instant(instant) => parse_rfc3339(instant),
        StopAfter::DurationSecs(secs) => {
            let duration = SignedDuration::from_secs(i64::try_from(*secs).ok()?);
            period_start(state)?.checked_add(duration).ok()
        }
    }
}

/// States enabled before `limits_since` existed count from when they were last enabled.
fn period_start(state: &AutomationState) -> Option<Timestamp> {
    let enabled_at = || {
        let toggle = state.last_toggle.as_ref().filter(|toggle| toggle.enabled)?;
        Some(toggle.at.as_str())
    };
    state
        .limits_since
        .as_deref()
        .or_else(enabled_at)
        .and_then(parse_rfc3339)
}

fn completed_runs(store: &RunStore, name: &str, since: Option<Timestamp>) -> Result<u64, String> {
    let since_ms = since.map(|since| since.as_millisecond() as u64);
    let counts = |run: &RunState| {
        run.status == RunStatus::Completed
            && run.ended_at_ms > since_ms
            && !run.trigger.as_ref().is_some_and(|trigger| trigger.test)
    };
    Ok(store
        .run_ids(name)?
        .iter()
        .filter_map(|id| store.run(name, id).ok())
        .filter(counts)
        .count() as u64)
}
