use super::campaign::wait_until;
use super::*;
use crate::store::events::SkipReason;

const QUEUE: &str =
    "trigger: { capacity: true }\nconcurrency: { max_runs: 2 }\npools: { active: 2 }\n";

impl Harness {
    fn queue(ends: impl IntoIterator<Item = TurnEnd>) -> Self {
        let harness = Self::routine(QUEUE, FakeSessions::ending(ends));
        harness.save(enabled_with_failures(0));
        harness
    }

    fn run_ids(&self) -> Vec<String> {
        self.scratch.store().run_ids("demo").unwrap()
    }
}

#[test]
fn an_ended_run_starts_the_next_until_one_finds_nothing_to_do() {
    let harness = Harness::queue([replied("Done"), replied("NOOP")]);

    let first = harness.run();

    assert_eq!(first.outcome, Some(RunOutcome::Reported));
    let next = harness.run_ids().into_iter().find(|id| *id != first.id);
    let next = next.unwrap();
    wait_until(|| !harness.executor.owns(&next));
    let next = harness.scratch.store().run("demo", &next).unwrap();
    let source = next.trigger.map(|trigger| trigger.source);
    assert_eq!(
        (source, next.outcome),
        (Some(RunSource::Capacity), Some(RunOutcome::Noop))
    );
    assert_eq!(harness.run_ids().len(), 2);
}

#[test]
fn a_refill_that_cannot_start_leaves_the_ended_run_as_it_is() {
    let harness = Harness::queue([]);
    let request = harness.claim(false, now());
    let index = harness
        .scratch
        .0
        .join("data/automations/demo/index/trigger_key");
    fs::remove_dir_all(&index).unwrap();
    fs::write(&index, "").unwrap();

    harness.executor.run(&request, None);

    let run = harness.state_of(&request);
    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    assert_eq!(harness.run_ids(), vec![run.id]);
}

const ON_TURNS: &str = "trigger: { event: [{ source: app, type: agent.done }] }\n";

impl Harness {
    fn queue_turn(&self) -> String {
        let trigger = RunTrigger {
            source: RunSource::Event,
            trigger_key: "app:agent.done:t2:claude:2".into(),
            scheduled_for: None,
            definition_hash: Some(self.hash()),
            test: false,
            task_id: Some("t2".into()),
        };
        let writer = self.scratch.store().writer("demo").unwrap();
        let (Claim::Created(id) | Claim::Existing(id)) = writer.claim(trigger).unwrap();
        let payload = json!({ "source": "app", "type": "agent.done", "task": { "id": "t2" } });
        writer.save_payload(&id, &payload).unwrap();
        let queued = RunEvent::Skipped {
            reason: SkipReason::Capped,
            missed: None,
            queued: true,
        };
        writer.append(&id, &queued).unwrap();
        id
    }

    fn status_of(&self, id: &str) -> RunStatus {
        self.scratch.store().run("demo", id).unwrap().status
    }
}

#[test]
fn an_ended_run_starts_the_event_queued_for_its_slot() {
    let harness = Harness::routine(ON_TURNS, FakeSessions::ending([replied("Done")]));
    harness.save(enabled_with_failures(0));
    let queued = harness.queue_turn();

    harness.run();

    wait_until(|| harness.status_of(&queued) == RunStatus::Completed);
}

#[test]
fn queued_events_stay_queued_while_the_app_quits_or_they_cannot_start() {
    let harness = Harness::routine(ON_TURNS, FakeSessions::default());
    harness.save(enabled_with_failures(0));
    let queued = harness.queue_turn();
    let state = harness.scratch.0.join("data/automations/demo/state.json");
    let saved = fs::read(&state).unwrap();
    fs::write(&state, "{").unwrap();
    Executor::start_queued(&harness.executor, "demo");
    fs::write(&state, saved).unwrap();
    assert_eq!(harness.status_of(&queued), RunStatus::Queued);

    harness.executor.halt();
    Executor::start_queued(&harness.executor, "demo");

    assert_eq!(harness.status_of(&queued), RunStatus::Queued);
}
