use super::*;

const TURNS: &str = "    - { source: app, type: agent.done }\n";
const WIDE_POOL: &str = "pools: { active: 5 }\n";
const STARTED: (RunStatus, Option<SkipReason>) = (RunStatus::Starting, None);
const WAITS: (RunStatus, Option<SkipReason>) =
    (RunStatus::Queued, Some(SkipReason::AlreadyRunning));

fn on_turns_and_cli(extra: &str) -> String {
    on_events(TURNS, &format!("  cli: true\n{WIDE_POOL}{extra}"))
}

impl Harness {
    fn turn_in(&self, task: &str, at: u64) -> (RunStatus, Option<SkipReason>) {
        let run = self.fired(agent_done(task, "claude", at)).remove(0);
        (run.1, run.2)
    }

    fn fired_by_cli(&self, key: &str) -> (RunStatus, Option<SkipReason>) {
        let run = self.fire(key, None).unwrap().run;
        (run.status, run.skip_reason)
    }

    fn keys(&self) -> Vec<Option<String>> {
        let mut runs = self
            .scratch
            .store()
            .list_runs("demo", None, 50)
            .unwrap()
            .runs;
        runs.sort_by(|one, other| one.id.cmp(&other.id));
        runs.into_iter().map(|run| run.concurrency_key).collect()
    }
}

#[test]
fn a_configured_key_serializes_events_about_different_tasks() {
    let harness = Harness::enabled(&on_turns_and_cli(
        "concurrency: { key: \"{automation}\" }\n",
    ));

    assert_eq!(harness.turn_in("t1", 1), STARTED);
    assert_eq!(harness.turn_in("t2", 2), WAITS);

    let shared = Some("demo".to_string());
    assert_eq!(harness.keys(), [shared.clone(), shared]);
}

#[test]
fn a_run_only_counts_the_active_runs_of_its_key() {
    let harness = Harness::enabled(&on_turns_and_cli(""));

    assert_eq!(harness.turn_in("t1", 1), STARTED);
    assert_eq!(harness.fired_by_cli("a"), STARTED);
    assert_eq!(
        harness.fired_by_cli("b"),
        (RunStatus::Skipped, Some(SkipReason::AlreadyRunning))
    );
}

#[test]
fn a_run_parked_on_a_wait_does_not_hold_back_those_of_other_keys() {
    let one_slot = on_turns_and_cli("").replace("active: 5", "active: 1");
    let harness = Harness::enabled(&one_slot);
    assert_eq!(harness.turn_in("t1", 1), STARTED);
    let (parked, _) = harness.executed().remove(0);
    let created = RunEvent::ItemCreated {
        item: "routine".into(),
        version: "1".into(),
        title: None,
        data: Default::default(),
    };
    harness.end(&parked.run_id, created);
    let waiting = RunEvent::ItemStatus {
        item: "routine".into(),
        status: ItemStatus::Waiting,
        phase: None,
        stage: None,
        cause: None,
        counter: None,
    };
    harness.end(&parked.run_id, waiting);

    assert_eq!(harness.fired_by_cli("a"), STARTED);
    assert_eq!(harness.turn_in("t1", 2), WAITS);
}

#[test]
fn a_run_of_another_key_still_takes_its_place_in_the_pool() {
    let one_slot = on_turns_and_cli("").replace("active: 5", "active: 1");
    let harness = Harness::enabled(&one_slot);

    assert_eq!(harness.turn_in("t1", 1), STARTED);
    assert_eq!(
        harness.fired_by_cli("a"),
        (RunStatus::Skipped, Some(SkipReason::Capped))
    );
}

#[test]
fn events_for_a_target_that_names_its_task_serialize_on_it() {
    let existing =
        on_turns_and_cli("").replace("[api] }", "[api], task: existing, existing_task: fixed }");
    let harness = Harness::enabled(&existing);

    assert_eq!(harness.turn_in("t1", 1), STARTED);
    assert_eq!(harness.turn_in("t2", 2), WAITS);
    assert_eq!(harness.keys()[1].as_deref(), Some("task:fixed"));
}

#[test]
fn a_run_claimed_before_keys_were_recorded_counts_under_the_key_it_would_take() {
    let harness = Harness::enabled(&on_turns_and_cli(""));
    let trigger = RunTrigger {
        source: RunSource::Event,
        trigger_key: "app:agent.done:old".into(),
        scheduled_for: None,
        definition_hash: None,
        test: false,
        task_id: Some("t1".into()),
    };
    let writer = harness.scratch.store().writer("demo").unwrap();
    writer.claim(trigger).unwrap();
    drop(writer);

    assert_eq!(harness.turn_in("t2", 1), STARTED);
    assert_eq!(harness.turn_in("t1", 2), WAITS);
}

#[test]
fn a_queued_event_starts_under_the_key_of_the_edited_definition() {
    let harness = Harness::enabled(&on_turns_and_cli("concurrency: { key: shared }\n"));
    assert_eq!(harness.turn_in("t1", 1), STARTED);
    assert_eq!(harness.turn_in("t2", 2), WAITS);

    harness.scratch.define("demo", &on_turns_and_cli(""));
    let (store, executor) = (harness.scratch.store(), harness.executor.as_ref());
    crate::actions::queue::start_queued(&store, executor, &harness.campaign(), now()).unwrap();

    let keys = harness.keys();
    assert_eq!(keys, [Some("shared".into()), Some("task:t2".into())]);
}
