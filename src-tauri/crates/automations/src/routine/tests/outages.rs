use super::campaign::{by_branch, item, wait_until, CAMPAIGN};
use super::takeover::only_item;
use super::waits::settles;
use super::*;
use crate::actions::intervene::RetryDefinition;
use crate::definition::AgentSettings;
use crate::outages::Outage;
use crate::store::events::{SkipReason, StepAttemptState};
use wtm_base::agent_session::BlockKind;

const REFUSED: &str = "You've hit your limit";
const ITEM_A: &str = r#"{"items":[{"id":"a","version":"1"}]}"#;

fn refused(kind: BlockKind) -> TurnEnd {
    TurnEnd::Blocked(AgentBlock {
        kind,
        message: REFUSED.into(),
        renews_at: None,
    })
}

fn limited() -> TurnEnd {
    refused(BlockKind::UsageLimit)
}

pub(super) fn claude() -> AgentSettings {
    AgentSettings {
        id: "claude".into(),
        model: "default".into(),
        effort: None,
        permission: Default::default(),
    }
}

impl Harness {
    fn outage(&self) -> Option<Outage> {
        self.scratch.store().outage(&claude())
    }

    /// Makes the agent's next check due and waits for it to end.
    pub(super) fn check_agent(&self, executor: &RoutineExecutor) {
        let path = self.scratch.0.join("data/automations/agent-outages.json");
        let mut outages: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        outages[0]["next_check_ms"] = json!(0);
        fs::write(&path, outages.to_string()).unwrap();
        executor.wake_waiting();
        wait_until(|| executor.checking.lock().unwrap().is_empty());
    }

    fn turns(&self) -> usize {
        self.sessions.turns.lock().unwrap().len()
    }
}

fn only_attempt(run: &RunState) -> &StepAttemptState {
    let [attempt] = run.items[0].steps.as_slice() else {
        panic!("expected one attempt: {:?}", run.items[0].steps);
    };
    attempt
}

fn waits_for_agent(run: &RunState) {
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.items[0].status, ItemStatus::Active);
    let attempt = only_attempt(run);
    assert_eq!((attempt.attempt, attempt.status), (1, StepStatus::Waiting));
    assert_eq!(
        attempt.cause.as_deref(),
        Some("agent_usage_limit: You've hit your limit")
    );
    let wait = attempt.wait.as_ref().unwrap();
    assert_eq!(wait.agent_out.as_deref(), Some("claude"));
}

#[test]
fn a_refused_step_waits_and_its_attempt_goes_on_once_the_agent_answers() {
    let harness = Harness::routine("", FakeSessions::ending([limited(), limited()]));
    harness.save(enabled_with_failures(2));

    let run = harness.run();

    waits_for_agent(&run);
    assert_eq!(*harness.sessions.closed.lock().unwrap(), ["s1"]);
    assert_eq!(harness.automation().consecutive_failures, 2);
    harness.executor.wake_waiting();
    assert_eq!(harness.turns(), 1);

    harness.check_agent(&harness.executor);
    waits_for_agent(&harness.state(&run.id));
    assert_eq!(harness.outage().unwrap().checks, 1);

    harness.check_agent(&harness.executor);
    settles(&harness, &run.id, RunStatus::Completed);
    let ended = harness.state(&run.id);
    let attempt = only_attempt(&ended);
    assert_eq!(
        (attempt.attempt, attempt.status),
        (1, StepStatus::Succeeded)
    );
    assert_eq!(
        (attempt.cause.as_ref(), attempt.wait.as_ref()),
        (None, None)
    );
    assert_eq!(harness.outage(), None);
    let started = harness.sessions.started.lock().unwrap();
    let check = &started[1];
    assert_eq!((check.read_only, check.resume.as_deref()), (true, None));
    assert_eq!(started[3].resume.as_deref(), Some("c-s1"));
    assert!(harness.sessions.places.lock().unwrap()[1].is_scratch());
}

#[test]
fn runs_that_reach_the_agent_meanwhile_wait_without_a_turn() {
    let harness = Harness::routine(
        "concurrency: { max_runs: 2 }\n",
        FakeSessions::ending([limited()]),
    );
    let first = harness.run();
    let second = harness.run();

    waits_for_agent(&second);
    assert_eq!(harness.turns(), 1);
    let outage = harness.outage().unwrap();
    assert_eq!(outage.automations, ["demo"]);
    assert_eq!(outage.run_id, first.id);

    harness.check_agent(&harness.executor);
    settles(&harness, &first.id, RunStatus::Completed);
    settles(&harness, &second.id, RunStatus::Completed);
}

#[test]
fn a_check_that_does_not_answer_keeps_the_outage() {
    let ends = [refused(BlockKind::SignedOut), TurnEnd::TimedOut];
    let harness = Harness::routine("", FakeSessions::ending(ends));
    let run = harness.run();

    harness.check_agent(&harness.executor);

    assert_eq!(harness.outage().unwrap().checks, 1);
    assert_eq!(
        only_attempt(&harness.state(&run.id)).cause.as_deref(),
        Some("agent_signed_out: You've hit your limit")
    );
}

#[test]
fn a_step_goes_on_to_show_what_is_wrong_when_checks_give_no_answer() {
    let ends = [
        limited(),
        TurnEnd::TimedOut,
        TurnEnd::TimedOut,
        TurnEnd::TimedOut,
        TurnEnd::TimedOut,
    ];
    let harness = Harness::routine("", FakeSessions::ending(ends));
    let run = harness.run();

    harness.check_agent(&harness.executor);
    harness.check_agent(&harness.executor);
    waits_for_agent(&harness.state(&run.id));
    harness.check_agent(&harness.executor);

    settles(&harness, &run.id, RunStatus::Failed);
    assert_eq!(harness.outage(), None);
}

#[test]
fn an_agent_whose_check_does_not_start_is_still_out() {
    let harness = Harness::routine("", FakeSessions::ending([limited()]));
    harness.run();
    fs::write(harness.scratch.0.join("data/automations/.agent-check"), "").unwrap();

    harness.check_agent(&harness.executor);

    assert_eq!(harness.outage().unwrap().checks, 1);
    assert_eq!(harness.turns(), 1);
}

#[test]
fn an_outage_nothing_waits_for_ends_without_a_check() {
    let harness = Harness::routine("", FakeSessions::ending([limited()]));
    harness.run();
    harness.executor.parked.lock().unwrap().clear();

    harness.check_agent(&harness.executor);

    assert_eq!(harness.outage(), None);
    assert_eq!(harness.turns(), 1);
}

#[test]
fn a_check_the_app_quits_says_nothing_about_the_agent() {
    let harness = Harness::routine("", FakeSessions::ending([limited()]));
    harness.run();
    harness.executor.quitting.store(true, Ordering::SeqCst);

    harness.check_agent(&harness.executor);

    assert_eq!(harness.outage().unwrap().checks, 0);
}

#[test]
fn a_refusal_that_cannot_be_recorded_fails_the_step_with_what_the_agent_said() {
    let harness = Harness::routine("", FakeSessions::ending([limited()]));
    fs::create_dir_all(
        harness
            .scratch
            .0
            .join("data/automations/agent-outages.json"),
    )
    .unwrap();

    let run = harness.run();

    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(
        only_attempt(&run).cause.as_deref(),
        Some("agent_error: You've hit your limit")
    );
}

#[test]
fn an_outage_that_cannot_be_updated_still_holds_its_agent_back() {
    let harness = Harness::routine("", FakeSessions::ending([limited()]));
    let run = harness.run();
    let lock = harness
        .scratch
        .0
        .join("data/automations/.agent-outages.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();

    harness.check_agent(&harness.executor);

    assert!(harness.executor.held_by(&claude(), "other").is_some());
    assert_eq!(harness.outage().unwrap().automations, ["demo"]);
    waits_for_agent(&harness.state(&run.id));
}

#[test]
fn a_waiting_step_goes_on_after_a_restart() {
    let harness = Harness::routine("", FakeSessions::ending([limited()]));
    let run = harness.run();

    let restarted = harness.rearmed(&run.id);
    waits_for_agent(&harness.state(&run.id));
    assert_eq!(harness.turns(), 1);

    harness.check_agent(&restarted);
    settles(&harness, &run.id, RunStatus::Completed);
}

#[test]
fn a_waiting_step_goes_on_with_the_definition_its_run_kept() {
    for restarts in [false, true] {
        let harness = Harness::routine("", FakeSessions::ending([limited()]));
        let run = harness.run();
        let edited = "steps:\n  - id: other\n    agent: {}\n";
        harness.scratch.define(&format!("{TARGET}{edited}"));

        let executor = if restarts {
            harness.rearmed(&run.id)
        } else {
            harness.executor.clone()
        };
        harness.check_agent(&executor);

        settles(&harness, &run.id, RunStatus::Completed);
        assert_eq!(only_attempt(&harness.state(&run.id)).step, "main");
    }
}

#[test]
fn a_waiting_step_whose_definition_was_not_kept_fails_and_can_be_retried() {
    let harness = Harness::routine("", FakeSessions::ending([limited()]));
    let run = harness.run();
    harness
        .scratch
        .define(&format!("{TARGET}steps:\n  - id: main\n    agent: {{}}\n"));
    fs::remove_dir_all(harness.scratch.0.join("data/automations/demo/definitions")).unwrap();

    harness.check_agent(&harness.executor);

    settles(&harness, &run.id, RunStatus::Failed);
    let failed = harness.settled(&run.id);
    assert_eq!(
        failed.failure_reason,
        Some(FailureReason::DefinitionChanged)
    );
    assert_eq!(failed.items[0].status, ItemStatus::Failed);
    assert!(harness.executor.parked.lock().unwrap().is_empty());
    harness.retry(&run.id, RetryDefinition::Current).unwrap();
    settles(&harness, &run.id, RunStatus::Completed);
}

#[test]
fn a_waiting_step_can_be_taken_over_and_handed_back() {
    let harness = Harness::routine("", FakeSessions::ending([limited()]));
    let run = harness.run();
    let wait = Duration::from_secs(20);

    let taken = harness.take_over(&run.id, wait).unwrap();

    assert_eq!(taken.status, ItemStatus::Paused);
    assert_eq!(taken.conversation_id.as_deref(), Some("c-s1"));
    let paused = harness.settled(&run.id);
    assert_eq!(paused.outcome, Some(RunOutcome::NeedsAttention));
    assert_eq!(only_attempt(&paused).status, StepStatus::Canceled);
    assert!(!harness.executor.take_over(
        "demo",
        &run.id,
        only_item(&run.id).item.unwrap_or("routine")
    ));

    harness.hand_back(&run.id, Some("Use rebase")).unwrap();
    wait_until(|| harness.executor.parked.lock().unwrap().len() == 1);
    assert_eq!(harness.turns(), 1);
    harness.check_agent(&harness.executor);
    settles(&harness, &run.id, RunStatus::Completed);
    assert!(harness.prompts().last().unwrap().contains("Use rebase"));
}

#[test]
fn a_note_in_a_refused_prompt_is_sent_again() {
    let interrupted = TurnEnd::Ended {
        code: Some(1),
        message: None,
    };
    let harness = Harness::routine(
        "steps:\n  - id: main\n    on_fail: block\n    agent: {}\n",
        FakeSessions::ending([interrupted, limited()]),
    );
    let run = harness.run();
    let wait = Duration::from_secs(20);
    harness.take_over(&run.id, wait).unwrap();
    harness.hand_back(&run.id, Some("Use rebase")).unwrap();
    wait_until(|| harness.outage().is_some());
    wait_until(|| harness.executor.parked.lock().unwrap().len() == 1);

    harness.check_agent(&harness.executor);

    settles(&harness, &run.id, RunStatus::Completed);
    assert!(harness.prompts().last().unwrap().contains("Use rebase"));
}

#[test]
fn a_campaign_takes_no_items_until_its_agent_is_back() {
    let harness = Harness::campaign("", by_branch(None), FakeSessions::ending([limited()]));
    harness.selector_printing(ITEM_A);
    harness.save(enabled_with_failures(0));

    let first = harness.run();
    assert_eq!(item(&first, "a").status, ItemStatus::Active);
    let skipped = harness.run();
    assert_eq!(skipped.status, RunStatus::Skipped);
    assert_eq!(skipped.skip_reason, Some(SkipReason::UsageLimit));

    harness.check_agent(&harness.executor);
    wait_until(|| item(&harness.state(&first.id), "a").status == ItemStatus::Completed);
    let refilled = || harness.scratch.store().run_ids("demo").unwrap().len() > 2;
    wait_until(refilled);
}

#[test]
fn an_event_for_a_campaign_is_not_lost_while_its_agent_is_out() {
    let harness = Harness::campaign("", by_branch(None), FakeSessions::ending([limited()]));
    harness.scratch.define(TARGET);
    harness.run();
    harness
        .scratch
        .define(&format!("{CAMPAIGN}pools: {{ active: 2 }}\n"));
    harness.selector_printing(ITEM_A);

    let run = harness.run_with(false, Some(&json!({ "pr": 1 })));

    assert_eq!(item(&run, "a").steps[0].status, StepStatus::Waiting);
    assert_eq!(harness.turns(), 1);
}
