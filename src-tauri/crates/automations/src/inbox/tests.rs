use std::path::PathBuf;

use tauri::test::{mock_builder, mock_context, noop_assets};

use super::*;
use crate::routine::HUMAN_TAKEOVER;
use crate::store::events::{
    FailureReason, LoggedEvent, RunEvent, RunOutcome, RunSource, RunTrigger, ROUTINE_ITEM,
};
use crate::store::Claim;

const NAME: &str = "demo";
const CAMPAIGN_ITEM: &str = "WOR-1";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-inbox-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn store(&self) -> RunStore {
        RunStore::new(&self.0)
    }

    fn run(&self, events: &[RunEvent]) -> String {
        let writer = self.store().writer(NAME).unwrap();
        let trigger = RunTrigger {
            source: RunSource::Manual,
            trigger_key: uuid::Uuid::new_v4().to_string(),
            scheduled_for: None,
            definition_hash: None,
            test: false,
            task_id: None,
        };
        let Claim::Created(id) = writer.claim(trigger).unwrap() else {
            panic!("expected a new run");
        };
        for event in [RunEvent::Started].iter().chain(events) {
            writer.append(&id, event).unwrap();
        }
        id
    }

    fn failed_run(&self, claimed_at_ms: u64, ended_at_ms: u64) -> String {
        let id = format!("{claimed_at_ms:013}-abcdef12");
        let log = self.store().events_path(NAME, &id).unwrap();
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        let reason = FailureReason::StepFailed;
        let failed = LoggedEvent {
            at_ms: ended_at_ms,
            event: RunEvent::Failed { reason },
        };
        fs::write(log, serde_json::to_string(&failed).unwrap() + "\n").unwrap();
        id
    }

    fn append(&self, id: &str, event: &RunEvent) {
        let writer = self.store().writer(NAME).unwrap();
        writer.append(id, event).unwrap();
    }

    fn listed(&self, limit: usize) -> Vec<String> {
        let runs = inbox_runs(&self.store(), NAME, limit).unwrap();
        runs.into_iter().map(|run| run.id).collect()
    }

    /// Whether a run with `events` is listed once a newer run fills the page.
    fn keeps(&self, events: &[RunEvent]) -> bool {
        let run = self.run(events);
        self.run(&[completed()]);
        self.listed(1).contains(&run)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn completed() -> RunEvent {
    RunEvent::Completed {
        outcome: RunOutcome::NeedsAttention,
    }
}

fn item(id: &str, status: ItemStatus, cause: Option<&str>) -> [RunEvent; 2] {
    let created = RunEvent::ItemCreated {
        item: id.into(),
        version: "1".into(),
        title: None,
        data: Default::default(),
    };
    let moved = RunEvent::ItemStatus {
        item: id.into(),
        status,
        phase: Some("review".into()),
        stage: None,
        cause: cause.map(Into::into),
        counter: None,
    };
    [created, moved]
}

fn active_on(step: StepStatus) -> Vec<RunEvent> {
    let attempt = RunEvent::StepStatus {
        item: ROUTINE_ITEM.into(),
        step: "review".into(),
        attempt: 1,
        status: step,
        process_end: None,
        exit_code: None,
        outcome: None,
        stage: None,
        verdict: None,
        cause: None,
        head: None,
    };
    ending(item(ROUTINE_ITEM, ItemStatus::Active, None), attempt)
}

fn ending(item: [RunEvent; 2], end: RunEvent) -> Vec<RunEvent> {
    item.into_iter().chain([end]).collect()
}

#[test]
fn keeps_a_waiting_routine_however_many_runs_follow() {
    let scratch = Scratch::new();
    let waiting = scratch.run(&item(ROUTINE_ITEM, ItemStatus::Waiting, None));
    let mut newer: Vec<String> = (0..4).map(|_| scratch.run(&[completed()])).collect();
    newer.reverse();

    assert_eq!(
        scratch.listed(2),
        vec![newer[0].clone(), newer[1].clone(), waiting]
    );
}

#[test]
fn lists_a_pending_run_once_when_the_page_already_holds_it() {
    let scratch = Scratch::new();
    let waiting = scratch.run(&item(ROUTINE_ITEM, ItemStatus::Waiting, None));
    assert_eq!(scratch.listed(1), vec![waiting.clone()]);
    let newer = scratch.run(&[completed()]);
    assert_eq!(scratch.listed(2), vec![newer, waiting]);
}

#[test]
fn keeps_items_waiting_in_a_campaign_run_that_ended() {
    let waiting = item(CAMPAIGN_ITEM, ItemStatus::Waiting, None);
    assert!(Scratch::new().keeps(&ending(waiting, completed())));
}

#[test]
fn keeps_an_active_item_whose_step_waits_holding_its_slot() {
    assert!(Scratch::new().keeps(&active_on(StepStatus::Waiting)));
}

#[test]
fn leaves_out_an_active_item_whose_step_runs() {
    assert!(!Scratch::new().keeps(&active_on(StepStatus::Running)));
}

#[test]
fn keeps_items_taken_over() {
    let taken = item(ROUTINE_ITEM, ItemStatus::Paused, Some(HUMAN_TAKEOVER));
    assert!(Scratch::new().keeps(&ending(taken, completed())));
}

#[test]
fn keeps_items_at_their_cost_limit() {
    let stopped = item(ROUTINE_ITEM, ItemStatus::Blocked, Some(COST_BUDGET));
    assert!(Scratch::new().keeps(&ending(stopped, completed())));
}

#[test]
fn leaves_out_items_blocked_for_another_reason() {
    let blocked = item(ROUTINE_ITEM, ItemStatus::Blocked, Some("verdict:reject"));
    assert!(!Scratch::new().keeps(&ending(blocked, completed())));
}

#[test]
fn leaves_out_waits_of_a_routine_that_ended() {
    let waiting = item(ROUTINE_ITEM, ItemStatus::Waiting, None);
    assert!(!Scratch::new().keeps(&ending(waiting, completed())));
}

#[test]
fn drops_an_earlier_run_once_it_is_answered_and_lists_it_when_it_waits_again() {
    let scratch = Scratch::new();
    let [created, waiting] = item(CAMPAIGN_ITEM, ItemStatus::Waiting, None);
    let [_, done] = item(CAMPAIGN_ITEM, ItemStatus::Active, None);
    let run = scratch.run(&[created, waiting.clone(), completed()]);
    let newer = scratch.run(&[completed()]);
    assert_eq!(scratch.listed(1), vec![newer.clone(), run.clone()]);

    scratch.append(&run, &done);
    assert_eq!(scratch.listed(1), vec![newer.clone()]);
    scratch.append(&run, &waiting);
    assert_eq!(scratch.listed(1), vec![newer, run]);
}

#[test]
fn keeps_the_result_of_a_run_answered_late_until_newer_runs_fill_the_page() {
    let scratch = Scratch::new();
    let late = scratch.failed_run(1_000, 3_000);
    let newer = scratch.failed_run(2_000, 2_500);
    assert_eq!(scratch.listed(1), vec![newer, late]);

    let newest = scratch.failed_run(4_000, 4_500);
    assert_eq!(scratch.listed(1), vec![newest]);
}

#[test]
fn reads_an_unchanged_run_with_nothing_pending_only_once() {
    let scratch = Scratch::new();
    let settled = scratch.run(&[completed()]);
    scratch.run(&[completed()]);
    scratch.listed(1);

    let log = scratch.store().events_path(NAME, &settled).unwrap();
    let known = LEFT_OUT.lock().unwrap().get(&log).copied();
    assert!(known.is_some());
    assert_eq!(known, log_stamp(&log));
    assert_eq!(scratch.listed(1).len(), 1);
}

#[test]
fn skips_earlier_runs_that_cannot_be_read() {
    let scratch = Scratch::new();
    let corrupt = scratch.run(&[]);
    let missing = scratch.run(&[]);
    let newer = scratch.run(&[completed()]);
    let store = scratch.store();
    fs::write(store.events_path(NAME, &corrupt).unwrap(), "garbage\n").unwrap();
    fs::remove_file(store.events_path(NAME, &missing).unwrap()).unwrap();
    assert_eq!(scratch.listed(1), vec![newer]);
}

#[test]
fn the_command_lists_from_app_data() {
    let scratch = Scratch::new();
    let id = scratch.run(&[completed()]);
    let mut context = mock_context(noop_assets());
    context.config_mut().identifier = scratch.0.to_string_lossy().into_owned();
    let app = mock_builder().build(context).unwrap();

    let listed = automation_inbox_runs(app.handle().clone(), NAME.into(), 10);
    let runs = tauri::async_runtime::block_on(listed).unwrap();
    assert_eq!(runs[0].id, id);
}
