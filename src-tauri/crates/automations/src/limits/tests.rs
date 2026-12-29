use std::fs;
use std::path::PathBuf;

use super::*;
use crate::store::events::{FailureReason, RunEvent, RunOutcome, RunSource, RunTrigger};
use crate::store::Claim;

const NAME: &str = "demo";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-limits-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn store(&self) -> RunStore {
        RunStore::new(&self.0)
    }

    fn end_run(&self, test: bool, event: RunEvent) {
        let writer = self.store().writer(NAME).unwrap();
        let trigger = RunTrigger {
            source: RunSource::Manual,
            trigger_key: uuid::Uuid::new_v4().to_string(),
            scheduled_for: None,
            definition_hash: None,
            test,
            task_id: None,
        };
        let (Claim::Created(id) | Claim::Existing(id)) = writer.claim(trigger).unwrap();
        writer.append(&id, &event).unwrap();
    }

    fn complete_run(&self) {
        self.end_run(false, completed());
    }

    fn enforce(
        &self,
        completion: &Completion,
        state: &AutomationState,
        now: Timestamp,
    ) -> AutomationState {
        let store = self.store();
        let writer = store.writer(NAME).unwrap();
        writer.save_state(state).unwrap();
        let enforced = enforce(&store, &writer, NAME, completion, now).unwrap();
        assert_eq!(store.state(NAME).unwrap(), enforced);
        enforced
    }

    fn renewed(
        &self,
        completion: &Completion,
        since: Option<&str>,
        now: Timestamp,
    ) -> Result<Option<String>, String> {
        let mut state = AutomationState {
            limits_since: since.map(String::from),
            ..AutomationState::default()
        };
        renew(&self.store(), NAME, completion, &mut state, now)?;
        Ok(state.limits_since)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn completed() -> RunEvent {
    RunEvent::Completed {
        outcome: RunOutcome::Noop,
    }
}

fn utc(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn enabled_since(since: &str) -> AutomationState {
    AutomationState {
        enabled: true,
        pause_reason: None,
        limits_since: Some(since.into()),
        ..AutomationState::default()
    }
}

fn max_runs(max_runs: u64) -> Completion {
    Completion {
        max_runs: Some(max_runs),
        ..Completion::default()
    }
}

fn stop_after(stop_after: StopAfter) -> Completion {
    Completion {
        stop_after: Some(stop_after),
        ..Completion::default()
    }
}

fn one_day() -> Completion {
    stop_after(StopAfter::DurationSecs(86_400))
}

fn at_noon() -> Completion {
    stop_after(StopAfter::Instant("2030-01-01T09:00:00-03:00".into()))
}

fn pause(state: &AutomationState) -> Option<(PauseReason, &str)> {
    let toggle = state.last_toggle.as_ref()?;
    assert_eq!((state.enabled, toggle.by), (false, Actor::Auto));
    Some((state.pause_reason?, toggle.reason.as_deref()?))
}

#[test]
fn an_instant_pauses_the_automation_once_it_passes() {
    let scratch = Scratch::new();
    let state = enabled_since("2029-12-01T00:00:00Z");

    let before = scratch.enforce(&at_noon(), &state, utc("2030-01-01T11:59:59Z"));
    assert_eq!(before, state);

    let after = scratch.enforce(&at_noon(), &state, utc("2030-01-01T12:00:00Z"));
    assert_eq!(
        pause(&after),
        Some((
            PauseReason::StopAfter,
            "reached completion.stop_after (2030-01-01T12:00:00Z)"
        ))
    );
}

#[test]
fn a_duration_counts_from_the_start_of_the_period() {
    let scratch = Scratch::new();
    let state = enabled_since("2030-01-01T06:00:00.500Z");

    let before = scratch.enforce(&one_day(), &state, utc("2030-01-02T06:00:00Z"));
    assert!(before.enabled);

    let after = scratch.enforce(&one_day(), &state, utc("2030-01-02T06:00:01Z"));
    assert_eq!(after.pause_reason, Some(PauseReason::StopAfter));
}

#[test]
fn a_duration_no_calendar_reaches_never_stops_the_automation() {
    let state = enabled_since("2030-01-01T00:00:00Z");
    for secs in [u64::MAX, i64::MAX as u64] {
        let completion = stop_after(StopAfter::DurationSecs(secs));
        assert!(!stop_passed(&completion, &state, Timestamp::MAX));
    }
}

#[test]
fn a_state_without_a_period_counts_from_when_it_was_enabled() {
    let scratch = Scratch::new();
    let toggled = |enabled| AutomationState {
        enabled: true,
        limits_since: None,
        last_toggle: Some(Toggle {
            enabled,
            by: Actor::User,
            reason: None,
            at: "2030-01-01T00:00:00Z".into(),
        }),
        ..AutomationState::default()
    };
    let later = utc("2030-01-03T00:00:00Z");

    assert!(!scratch.enforce(&one_day(), &toggled(true), later).enabled);
    assert!(scratch.enforce(&one_day(), &toggled(false), later).enabled);
}

#[test]
fn only_completed_runs_that_are_not_tests_count() {
    let scratch = Scratch::new();
    let state = enabled_since("2020-01-01T00:00:00Z");
    let failed = RunEvent::Failed {
        reason: FailureReason::StepFailed,
    };
    scratch.complete_run();
    scratch.end_run(true, completed());
    scratch.end_run(false, failed);
    scratch.end_run(false, RunEvent::Canceled);

    assert!(
        scratch
            .enforce(&max_runs(2), &state, Timestamp::now())
            .enabled
    );

    scratch.complete_run();
    let paused = scratch.enforce(&max_runs(2), &state, Timestamp::now());
    assert_eq!(
        pause(&paused),
        Some((PauseReason::Completed, "reached completion.max_runs (2)"))
    );
}

#[test]
fn runs_completed_before_the_period_do_not_count() {
    let scratch = Scratch::new();
    scratch.complete_run();
    let state = enabled_since("2100-01-01T00:00:00Z");

    assert!(
        scratch
            .enforce(&max_runs(1), &state, Timestamp::now())
            .enabled
    );
}

#[test]
fn a_paused_automation_keeps_its_pause_reason() {
    let scratch = Scratch::new();
    let state = AutomationState::default();

    let enforced = scratch.enforce(&at_noon(), &state, utc("2031-01-01T00:00:00Z"));

    assert_eq!(enforced.pause_reason, Some(PauseReason::New));
}

#[test]
fn enabling_starts_a_period_only_when_none_is_open() {
    let scratch = Scratch::new();
    let now = utc("2030-01-01T12:00:00Z");
    let started = Some("2030-01-01T12:00:00.000Z".to_string());
    let open = "2030-01-01T00:00:00Z";
    let expired = "2029-12-31T00:00:00Z";
    let long_ago = "2020-01-01T00:00:00Z";
    scratch.complete_run();

    assert_eq!(scratch.renewed(&one_day(), None, now), Ok(started.clone()));
    assert_eq!(
        scratch.renewed(&one_day(), Some(open), now),
        Ok(Some(open.into()))
    );
    assert_eq!(
        scratch.renewed(&one_day(), Some(expired), now),
        Ok(started.clone())
    );
    assert_eq!(
        scratch.renewed(&max_runs(2), Some(long_ago), now),
        Ok(Some(long_ago.into()))
    );
    assert_eq!(
        scratch.renewed(&max_runs(1), Some(long_ago), now),
        Ok(started)
    );
}

#[test]
fn an_instant_that_passed_refuses_to_enable_until_it_changes() {
    let scratch = Scratch::new();
    let open = "2030-01-01T00:00:00Z";

    assert_eq!(
        scratch.renewed(&at_noon(), Some(open), utc("2030-01-01T12:00:00Z")),
        Err("demo stopped at 2030-01-01T09:00:00-03:00 (completion.stop_after); change that limit to resume it".into())
    );
    assert_eq!(
        scratch.renewed(&at_noon(), Some(open), utc("2030-01-01T11:00:00Z")),
        Ok(Some(open.into()))
    );
}
