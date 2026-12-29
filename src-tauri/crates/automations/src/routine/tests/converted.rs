//! Items of a campaign whose automation became a routine.

use super::campaign::{by_branch, item, wait_until};
use super::*;
use crate::actions::intervene::{start_items_due_a_slot, RetryDefinition};
use crate::store::events::{StepStatus, AWAITING_SLOT};

const ITEM_A: &str = r#"{"items":[{"id":"a","version":"1"}]}"#;
const ITEMS_AB: &str = r#"{"items":[{"id":"a","version":"1"},{"id":"b","version":"1"}]}"#;
const WAITS: &str =
    "pools: { active: 2 }\nsteps:\n  - id: go\n    wait: { signal: deploy }\n    timeout: 1h\n";
const BLOCKS: &str = "steps:\n  - id: work\n    command: [/usr/bin/false]\n    on_fail: block\n";

/// Its first step picks the unit of each new run, which a campaign's item must never run.
const ROUTINE: &str = "target: { workspace: Acme, task: none }\nagent: { id: claude }\nsteps:\n  - id: pick\n    task: none\n    command: [/usr/bin/false]\n    defines_item: true\n";
const GO: &str = "  - id: go\n    wait: { signal: deploy }\n    timeout: 2h\n";
const WORK: &str = "  - id: work\n    command: [/bin/sh, -c, 'printf \"{{\\\"item\\\":\\\"%s\\\",\\\"task\\\":\\\"%s\\\"}}\" \"$WTM_ITEM_ID\" \"$WTM_TASK_ID\" > \"$WTM_STEP_RESULT\"']\n";

impl Harness {
    fn converted(campaign: &str, items: &str, routine_steps: &str) -> (Self, RunState) {
        let harness = Self::campaign(campaign, by_branch(None), FakeSessions::default());
        harness.selector_printing(items);
        let run = harness.run();
        harness.scratch.define(&format!("{ROUTINE}{routine_steps}"));
        (harness, run)
    }

    fn pinned_to_the_routine(&self, run_id: &str) -> bool {
        self.state(run_id).pinned_hash() == Some(self.hash().as_str())
    }

    /// The item worked as itself, in the task it had, and its run is as the campaign left it.
    fn went_on_as_itself(&self, before: &RunState, id: &str) {
        wait_until(|| item(&self.state(&before.id), id).status == ItemStatus::Completed);
        let run = self.state(&before.id);
        let went_on = item(&run, id);
        let task = item(before, id).task_id.clone();
        assert!(task.is_some());
        assert_eq!(went_on.task_id, task);
        let result = went_on.steps.last().unwrap().result.clone();
        assert_eq!(result, Some(json!({ "item": id, "task": task })));
        assert_eq!(run.status, RunStatus::Completed);
        assert_eq!(run.ended_at_ms, before.ended_at_ms);
        assert_eq!(run.reopened_at_ms, None);
    }

    fn going_on_in_a_routine_run(&self) {
        let run = self.claim(false, now());
        let created = RunEvent::ItemCreated {
            item: ROUTINE_ITEM.into(),
            version: "1".into(),
            title: None,
            data: Default::default(),
        };
        let writer = self.scratch.store().writer("demo").unwrap();
        writer.append(&run.run_id, &created).unwrap();
        drop(writer);
        self.move_item(&run.run_id, ROUTINE_ITEM, ItemStatus::Active, None);
    }

    fn move_item(&self, run_id: &str, id: &str, status: ItemStatus, cause: Option<&str>) {
        let moved = RunEvent::ItemStatus {
            item: id.into(),
            status,
            phase: Some("work".into()),
            stage: None,
            cause: cause.map(String::from),
            counter: None,
        };
        let writer = self.scratch.store().writer("demo").unwrap();
        writer.append(run_id, &moved).unwrap();
    }
}

fn waits_go_on_with_the_routine(harness: &Harness, executor: &RoutineExecutor, before: &RunState) {
    wait_until(|| harness.pinned_to_the_routine(&before.id));
    wait_until(|| executor.parked.lock().unwrap().len() == 2);
    for id in ["a", "b"] {
        let waiting = item(&harness.state(&before.id), id).steps.clone();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].status, StepStatus::Waiting);
        harness
            .signal(&before.id, "go", Some(id), json!({}))
            .unwrap();
    }
    executor.wake_ready();
    for id in ["a", "b"] {
        harness.went_on_as_itself(before, id);
    }
}

#[test]
fn waiting_items_go_on_once_their_campaign_becomes_a_routine() {
    let (harness, before) = Harness::converted(WAITS, ITEMS_AB, &format!("{GO}{WORK}"));

    harness.executor.wake_ready();

    waits_go_on_with_the_routine(&harness, &harness.executor, &before);
}

#[test]
fn waiting_items_go_on_after_a_restart_on_the_routine_their_campaign_became() {
    let (harness, before) = Harness::converted(WAITS, ITEMS_AB, &format!("{GO}{WORK}"));

    let restarted = harness.rearmed(&before.id);

    waits_go_on_with_the_routine(&harness, &restarted, &before);
}

#[test]
fn quitting_while_an_item_goes_on_with_the_routine_leaves_its_run_completed() {
    let steps = format!("{GO}  - id: work\n    command: [/bin/sleep, '30']\n");
    let (harness, before) = Harness::converted(WAITS, ITEM_A, &steps);
    harness.executor.wake_ready();
    wait_until(|| harness.pinned_to_the_routine(&before.id));
    wait_until(|| harness.executor.parked.lock().unwrap().len() == 1);
    harness.signal(&before.id, "go", None, json!({})).unwrap();
    harness.executor.wake_ready();
    wait_until(|| item(&harness.state(&before.id), "a").phase.as_deref() == Some("work"));

    harness.executor.quit();

    let events = harness.scratch.store().events("demo", &before.id).unwrap();
    let recorded = |wanted: RunEvent| events.iter().any(|logged| logged.event == wanted);
    assert!(recorded(RunEvent::ItemInterrupted { item: "a".into() }));
    assert!(!recorded(RunEvent::Interrupted));
    assert_eq!(harness.state(&before.id).status, RunStatus::Completed);
}

#[test]
fn a_blocked_item_is_retried_on_the_routine_its_campaign_became() {
    let (harness, before) = Harness::converted(BLOCKS, ITEM_A, WORK);
    assert_eq!(item(&before, "a").status, ItemStatus::Blocked);

    harness.retry(&before.id, RetryDefinition::Current).unwrap();

    harness.went_on_as_itself(&before, "a");
}

#[test]
fn a_campaign_item_is_not_retried_from_the_step_that_picks_the_routine_s_item() {
    let (harness, before) = Harness::converted(BLOCKS, ITEM_A, WORK);

    let refused = harness.retry_from(&before.id, RetryDefinition::Current, Some("pick"));

    let reason = "Step pick would choose another item in place of a; retry it from a later step";
    assert_eq!(refused, Err(reason.into()));
    assert_eq!(harness.state(&before.id).items, before.items);
}

#[test]
fn a_waiting_campaign_item_is_not_retried_once_its_automation_is_a_routine() {
    let (harness, before) = Harness::converted(WAITS, ITEM_A, &format!("{GO}{WORK}"));

    let refused = harness.retry(&before.id, RetryDefinition::Current);

    let reason = "Item a is waiting; only a failed, blocked or taken-over item can be retried";
    assert_eq!(refused, Err(reason.into()));
}

#[test]
fn an_item_awaiting_a_slot_does_not_wait_for_the_runs_of_the_routine() {
    let (harness, before) = Harness::converted(BLOCKS, ITEM_A, &format!("{GO}{WORK}"));
    harness.move_item(&before.id, "a", ItemStatus::Queued, Some(AWAITING_SLOT));
    harness.going_on_in_a_routine_run();

    let store = harness.scratch.store();
    start_items_due_a_slot(&store, &harness.executor, &harness.definition(), now()).unwrap();

    let taken = RunEvent::ItemSlotTaken { item: "a".into() };
    let events = store.events("demo", &before.id).unwrap();
    assert!(events.iter().any(|logged| logged.event == taken));
}

/// The routine's `pick` step would define item `other`; `a` must fail on it as itself.
fn failed_instead_of_picking_another(harness: &Harness, run_id: &str) {
    wait_until(|| item(&harness.state(run_id), "a").status == ItemStatus::Failed);
    let run = harness.state(run_id);
    let failed = item(&run, "a");
    assert_eq!(failed.phase.as_deref(), Some("pick"));
    assert_eq!(failed.cause.as_deref(), Some(ITEM_ALREADY_DEFINED));
    let events = harness.scratch.store().events("demo", run_id).unwrap();
    let defined = |event: &RunEvent| matches!(event, RunEvent::ItemDefined { .. });
    assert!(!events.iter().any(|logged| defined(&logged.event)));
}

const PICK_OTHER: &str = "  - id: pick\n    command: [/bin/sh, -c, 'printf \"{{\\\"id\\\":\\\"other\\\"}}\" > \"$WTM_STEP_RESULT\"']\n    defines_item: true\n";

#[test]
fn a_waiting_item_does_not_become_the_one_a_later_step_picks() {
    let (harness, before) = Harness::converted(WAITS, ITEM_A, GO);
    harness.scratch.define(&format!(
        "target: {{ workspace: Acme, task: none }}\nagent: {{ id: claude }}\nsteps:\n{GO}{PICK_OTHER}{WORK}"
    ));
    harness.executor.wake_ready();
    wait_until(|| harness.pinned_to_the_routine(&before.id));
    wait_until(|| harness.executor.parked.lock().unwrap().len() == 1);

    harness.signal(&before.id, "go", None, json!({})).unwrap();
    harness.executor.wake_ready();

    failed_instead_of_picking_another(&harness, &before.id);
}

#[test]
fn a_retried_item_sent_back_to_the_step_that_picks_fails_instead() {
    let back = "  - id: work\n    command: [/usr/bin/false]\n    on_fail: { goto: pick, max: 1 }\n";
    let (harness, before) = Harness::converted(BLOCKS, ITEM_A, back);

    harness.retry(&before.id, RetryDefinition::Current).unwrap();

    failed_instead_of_picking_another(&harness, &before.id);
}

#[test]
fn failed_campaign_items_do_not_count_toward_the_pause_of_the_routine() {
    let fails = "  - id: work\n    command: [/usr/bin/false]\n";
    let (harness, before) = Harness::converted(BLOCKS, ITEM_A, fails);
    let count = || {
        harness
            .scratch
            .store()
            .state("demo")
            .unwrap()
            .consecutive_failures
    };
    let counted = count();

    harness.retry(&before.id, RetryDefinition::Current).unwrap();
    wait_until(|| item(&harness.state(&before.id), "a").status == ItemStatus::Failed);
    wait_until(|| !harness.executor.owns(&before.id));

    assert_eq!(count(), counted);
}

#[test]
fn an_item_retried_on_the_campaign_does_not_wait_for_the_runs_of_the_routine() {
    let (harness, before) = Harness::converted(BLOCKS, ITEM_A, WORK);
    harness.going_on_in_a_routine_run();

    let retried = harness
        .retry(&before.id, RetryDefinition::Original)
        .unwrap();

    assert_ne!(retried.cause.as_deref(), Some(AWAITING_SLOT));
}
