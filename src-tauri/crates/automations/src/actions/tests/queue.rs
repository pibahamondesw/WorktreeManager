use jiff::SignedDuration;

use super::*;
use crate::actions::cancel::cancel_run;
use crate::actions::queue::start_queued;

const TURNS: &str = "    - { source: app, type: agent.done }\n";

impl Harness {
    fn on_turns(extra: &str) -> Self {
        Self::enabled(&on_events(TURNS, extra))
    }

    /// The status and reason of the run the event left.
    fn turn(&self, task: &str, at: u64) -> (String, RunStatus, Option<SkipReason>) {
        let mut runs = self.event(agent_done(task, "claude", at)).unwrap();
        let run = runs.remove(0).fired.run;
        (run.run_id, run.status, run.skip_reason)
    }

    fn start_queued_at(&self, at: Timestamp) {
        let (store, executor) = (self.scratch.store(), self.executor.as_ref());
        start_queued(&store, executor, &self.campaign(), at).unwrap();
    }

    fn started_ids(&self) -> Vec<String> {
        let executed = self.executed().into_iter();
        executed.map(|(request, _)| request.run_id).collect()
    }

    fn reported(&self, run_id: &str) {
        self.end(run_id, completed(RunOutcome::Reported));
    }

    fn status(&self, run_id: &str) -> (RunStatus, Option<SkipReason>) {
        let run = self.scratch.store().run("demo", run_id).unwrap();
        (run.status, run.skip_reason)
    }
}

#[test]
fn events_over_the_pool_start_oldest_first_as_slots_free() {
    let harness = Harness::on_turns("");
    let (first, status, _) = harness.turn("t1", 1);
    assert_eq!(status, RunStatus::Starting);
    let (second, status, reason) = harness.turn("t2", 2);
    assert_eq!(
        (status, reason),
        (RunStatus::Queued, Some(SkipReason::Capped))
    );
    let (third, ..) = harness.turn("t3", 3);
    harness.start_queued_at(now());
    assert_eq!(harness.started_ids(), std::slice::from_ref(&first));

    harness.reported(&first);
    harness.start_queued_at(now());

    let executed = harness.executed();
    let (request, payload) = &executed[0];
    assert_eq!((executed.len(), &request.run_id), (1, &second));
    assert_eq!(payload.as_ref().unwrap()["task"]["id"], "t2");
    assert_eq!(harness.status(&second), (RunStatus::Starting, None));
    assert_eq!(harness.status(&third).0, RunStatus::Queued);
}

#[test]
fn a_new_event_does_not_overtake_those_already_queued() {
    let harness = Harness::on_turns("");
    let (first, ..) = harness.turn("t1", 1);
    let (second, ..) = harness.turn("t2", 2);
    harness.reported(&first);
    harness.executed();

    let (_, status, reason) = harness.turn("t3", 3);

    assert_eq!(
        (status, reason),
        (RunStatus::Queued, Some(SkipReason::Capped))
    );
    assert_eq!(harness.started_ids(), [second]);
}

#[test]
fn an_event_with_a_free_slot_starts_past_one_waiting_for_its_task() {
    let harness = Harness::on_turns("pools: { active: 5 }\n");
    harness.turn("t1", 1);
    let (_, status, reason) = harness.turn("t1", 2);
    assert_eq!(
        (status, reason),
        (RunStatus::Queued, Some(SkipReason::AlreadyRunning))
    );

    let (_, status, reason) = harness.turn("t2", 3);

    assert_eq!((status, reason), (RunStatus::Starting, None));
}

#[test]
fn a_newer_turn_of_the_same_agent_and_task_replaces_the_queued_one() {
    let harness = Harness::on_turns("pools: { active: 5 }\n");
    harness.turn("t1", 1);
    let (older, ..) = harness.turn("t1", 2);

    let (newer, status, _) = harness.turn("t1", 3);

    assert_eq!(status, RunStatus::Queued);
    assert_eq!(
        harness.status(&older),
        (RunStatus::Skipped, Some(SkipReason::Deduped))
    );
    assert_eq!(harness.turn("t1", 3).0, newer);
}

#[test]
fn different_events_about_one_task_all_wait() {
    let harness = Harness::enabled(&on_events(
        "    - { source: app, type: agent.done }\n    - { source: app, type: task.deleted }\n",
        "",
    ));
    harness.turn("t1", 1);
    let (turn, ..) = harness.turn("t1", 2);

    let deleted = harness.fired(task_event("task.deleted", None));

    assert_eq!(deleted[0].1, RunStatus::Queued);
    assert_eq!(harness.status(&turn).0, RunStatus::Queued);
}

#[test]
fn queued_events_wait_out_a_pause() {
    let harness = Harness::on_turns("");
    let (first, ..) = harness.turn("t1", 1);
    let (second, ..) = harness.turn("t2", 2);
    harness.executed();
    harness.pause(Actor::User, None).unwrap();
    harness.reported(&first);

    harness.start_queued_at(now());
    assert_eq!(harness.status(&second).0, RunStatus::Queued);

    harness.resume("demo", Actor::User, None).unwrap();
    harness.start_queued_at(now());
    assert_eq!(harness.started_ids(), [second]);
}

#[test]
fn a_queued_event_starts_on_the_edited_definition() {
    let harness = Harness::on_turns("");
    let (first, ..) = harness.turn("t1", 1);
    let (second, ..) = harness.turn("t2", 2);
    let before = harness.campaign().hash;
    harness.executed();
    harness
        .scratch
        .define("demo", &on_events(TURNS, "description: Edited\n"));
    harness.reported(&first);

    harness.start_queued_at(now());

    let edited = harness.campaign().hash;
    assert_ne!(edited, before);
    assert_eq!(harness.executed()[0].0.definition_hash, edited);
    let run = harness.scratch.store().run("demo", &second).unwrap();
    assert_eq!(run.pinned_hash(), Some(edited.as_str()));
}

#[test]
fn a_queued_event_the_definition_no_longer_listens_to_is_filtered() {
    for events in [
        "    - { source: app, type: task.created }\n",
        "    - { source: linear, type: issue.created, where: { team: ENG } }\n",
    ] {
        let harness = Harness::on_turns("");
        harness.turn("t1", 1);
        let (second, ..) = harness.turn("t2", 2);
        harness.scratch.define("demo", &on_events(events, ""));

        harness.start_queued_at(now());

        assert_eq!(
            harness.status(&second),
            (RunStatus::Skipped, Some(SkipReason::Filtered))
        );
    }
}

#[test]
fn an_event_queued_for_more_than_a_week_is_skipped_for_the_limit_it_waited_on() {
    let harness = Harness::on_turns("");
    let (first, ..) = harness.turn("t1", 1);
    let (second, ..) = harness.turn("t2", 2);
    harness.reported(&first);
    harness.executed();

    harness.start_queued_at(now() + SignedDuration::from_hours(7 * 24 + 1));

    assert_eq!(
        harness.status(&second),
        (RunStatus::Skipped, Some(SkipReason::Capped))
    );
    assert!(harness.executed().is_empty());
}

#[test]
fn the_owner_cancels_a_queued_event() {
    let harness = Harness::on_turns("");
    let (first, ..) = harness.turn("t1", 1);
    let (second, ..) = harness.turn("t2", 2);
    harness.executed();
    let store = harness.scratch.store();

    let canceled = cancel_run(&store, harness.executor.as_ref(), "demo", &second).unwrap();

    assert_eq!(canceled.status, RunStatus::Canceled);
    harness.reported(&first);
    harness.start_queued_at(now());
    assert!(harness.executed().is_empty());
}

#[test]
fn an_unreadable_payload_does_not_hold_back_the_other_events() {
    let harness = Harness::on_turns("");
    let (first, ..) = harness.turn("t1", 1);
    let (second, ..) = harness.turn("t2", 2);
    let (third, ..) = harness.turn("t3", 3);
    harness.executed();
    let folder = harness.scratch.store().run_dir("demo", &second).unwrap();
    fs::write(folder.join("payload.json"), "{").unwrap();
    harness.reported(&first);

    harness.start_queued_at(now());

    assert_eq!(harness.status(&second).0, RunStatus::Skipped);
    assert_eq!(harness.started_ids(), [third]);
}

#[test]
fn a_started_event_keeps_its_slot_from_a_capacity_run() {
    let harness = Harness::enabled(&on_events(
        TURNS,
        "  capacity: true\nconcurrency: { max_runs: 2 }\n",
    ));
    let (first, ..) = harness.turn("t1", 1);
    let (second, ..) = harness.turn("t2", 2);
    harness.executed();
    let ended = harness.end(&first, completed(RunOutcome::Reported));

    harness.start_queued_at(now());

    assert_eq!(harness.refill_routine(&harness.campaign(), &ended), None);
    assert_eq!(harness.started_ids(), [second]);
}

#[test]
fn a_campaign_queues_an_event_while_its_items_fill_the_pool() {
    let events = on_events(TURNS, "selector: { run: [/bin/true] }\n");
    let harness = Harness::enabled(&events.replace("[api] }", "[api], task: per-item }"));
    let (pass, _) = harness.executed().remove(0);
    let item = RunEvent::ItemCreated {
        item: "a".into(),
        version: "1".into(),
        title: None,
        data: Default::default(),
    };
    harness.end(&pass.run_id, item);
    harness.end(&pass.run_id, completed(RunOutcome::Dispatched));

    let (queued, status, reason) = harness.turn("t1", 1);
    assert_eq!(
        (status, reason),
        (RunStatus::Queued, Some(SkipReason::Capped))
    );

    let ended = RunEvent::ItemStatus {
        item: "a".into(),
        status: ItemStatus::Completed,
        phase: None,
        stage: None,
        cause: None,
        counter: None,
    };
    harness.end(&pass.run_id, ended);
    harness.start_queued_at(now());
    assert_eq!(harness.started_ids(), [queued]);
}

#[test]
fn a_routine_keeps_an_event_while_items_of_the_campaign_it_was_fill_the_pool() {
    let events = on_events(TURNS, "concurrency: { max_runs: 9 }\n");
    let steps = "steps:\n  - id: take\n    select: { linear: { filter: {} } }\n";
    let routine = events.replace("[api] }", "[api], task: none }");
    let harness = Harness::enabled(&format!("{routine}{steps}"));
    let (pass, _, _) = harness.turn("t0", 1);
    harness.executed();
    let item = RunEvent::ItemCreated {
        item: "a".into(),
        version: "1".into(),
        title: None,
        data: Default::default(),
    };
    harness.end(&pass, item);
    harness.end(&pass, completed(RunOutcome::Dispatched));

    let (queued, status, reason) = harness.turn("t1", 2);

    assert_eq!(
        (status, reason),
        (RunStatus::Queued, Some(SkipReason::Capped))
    );

    let ended = RunEvent::ItemStatus {
        item: "a".into(),
        status: ItemStatus::Completed,
        phase: None,
        stage: None,
        cause: None,
        counter: None,
    };
    harness.end(&pass, ended);
    harness.start_queued_at(now());
    assert_eq!(harness.started_ids(), [queued]);
}

#[test]
fn a_queued_event_of_an_unknown_source_is_filtered_out() {
    let harness = Harness::on_turns("");
    let (first, ..) = harness.turn("t1", 1);
    let (second, ..) = harness.turn("t2", 2);
    let writer = harness.scratch.store().writer("demo").unwrap();
    let unknown = json!({ "source": "elsewhere", "type": "agent.done" });
    writer.save_payload(&second, &unknown).unwrap();
    drop(writer);
    harness.reported(&first);

    harness.start_queued_at(now());

    assert_eq!(
        harness.status(&second),
        (RunStatus::Skipped, Some(SkipReason::Filtered))
    );
}
