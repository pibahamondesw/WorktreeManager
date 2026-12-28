use super::*;
use crate::actions::intervene::RetryDefinition;
use crate::store::events::StepAttemptState;

const FIX_AND_REVIEW: &str = "budgets: { cost_usd: 5 }
steps:
  - id: fix
    agent: {}
  - id: review
    agent: {}
";
const FRESH_FIX: &str = "budgets: { cost_usd: 5 }
steps:
  - id: fix
    agent: { fresh_session: true }
";
const OFTEN: Duration = Duration::from_millis(5);
const NEVER: Duration = Duration::from_secs(3600);

/// Answers each reading in turn, and the last one from then on.
struct FakeSpending {
    readings: Mutex<VecDeque<Result<f64, String>>>,
    asked: Mutex<Vec<SpendingScope>>,
}

impl Spending for FakeSpending {
    fn cost(&self, scope: &SpendingScope) -> Result<f64, String> {
        self.asked.lock().unwrap().push(scope.clone());
        let mut readings = self.readings.lock().unwrap();
        let next = readings.pop_front().unwrap();
        if readings.is_empty() {
            readings.push_back(next.clone());
        }
        next
    }
}

fn spending(
    steps: &str,
    sessions: FakeSessions,
    every: Duration,
    readings: impl IntoIterator<Item = Result<f64, String>>,
) -> (Harness, Arc<FakeSpending>) {
    let mut harness = Harness::routine(steps, sessions);
    let source = Arc::new(FakeSpending {
        readings: Mutex::new(readings.into_iter().collect()),
        asked: Mutex::default(),
    });
    harness.executor = harness.executor.clone().with_spending(source.clone());
    harness.executor.spending.every = every;
    (harness, source)
}

fn stopped_turn() -> FakeSessions {
    FakeSessions {
        until_interrupted: Mutex::new(Some(TurnEnd::Completed {
            reply: None,
            error: Some("stopped".into()),
        })),
        ..FakeSessions::default()
    }
}

fn blocked_by_cost(run: &RunState) -> bool {
    let item = &run.items[0];
    item.status == ItemStatus::Blocked && item.cause.as_deref() == Some(COST_BUDGET)
}

fn steps(run: &RunState) -> Vec<(&str, u32, StepStatus)> {
    let of = |step: &StepAttemptState| (step.attempt, step.status);
    let attempts = run.items[0].steps.iter();
    attempts
        .map(|step| (step.step.as_str(), of(step).0, of(step).1))
        .collect()
}

#[test]
fn a_turn_that_spends_the_budget_is_stopped_and_its_item_asks_the_owner() {
    let (harness, _) = spending(FIX_AND_REVIEW, stopped_turn(), OFTEN, [Ok(4.99), Ok(5.0)]);

    let run = harness.run();

    assert!(blocked_by_cost(&run));
    assert_eq!(run.outcome, Some(RunOutcome::NeedsAttention));
    assert_eq!(steps(&run), [("fix", 1, StepStatus::Failed)]);
    assert_eq!(run.items[0].steps[0].process_end, Some(ProcessEnd::Killed));
    assert_eq!(harness.sessions.interrupted.lock().unwrap()[0], "s1");
}

#[test]
fn a_step_does_not_start_once_the_earlier_ones_spent_the_budget() {
    let (harness, source) = spending(FIX_AND_REVIEW, FakeSessions::default(), NEVER, [Ok(6.0)]);

    let run = harness.run();

    assert!(blocked_by_cost(&run));
    assert_eq!(harness.prompts().len(), 1);
    assert_eq!(
        steps(&run),
        [
            ("fix", 1, StepStatus::Succeeded),
            ("review", 1, StepStatus::Failed)
        ]
    );
    let asked = source.asked.lock().unwrap();
    assert_eq!(asked[0].conversations, ["c-s1"]);
    assert_eq!(asked[0].task_id.as_deref(), Some("t1"));
    assert!(asked[0].since_ms <= run.claimed_at_ms.unwrap());
}

#[test]
fn a_retry_goes_on_from_where_it_stopped_with_another_budget_of_the_same_size() {
    let readings = [Ok(6.0), Ok(1.0)];
    let (harness, source) = spending(FIX_AND_REVIEW, FakeSessions::default(), NEVER, readings);
    let run = harness.run();
    assert!(blocked_by_cost(&run));

    harness.retry(&run.id, RetryDefinition::Current).unwrap();
    let run = harness.settled(&run.id);

    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    assert_eq!(run.items[0].cost_resets, 1);
    assert_eq!(steps(&run)[2], ("review", 2, StepStatus::Succeeded));
    let started = harness.sessions.started.lock().unwrap();
    assert_eq!(started[1].resume.as_deref(), Some("c-s1"));
    let asked = source.asked.lock().unwrap();
    assert!(asked[1].since_ms >= run.reopened_at_ms.unwrap());
}

#[test]
fn a_fresh_session_stopped_halfway_goes_on_in_its_conversation() {
    let (harness, _) = spending(FRESH_FIX, stopped_turn(), OFTEN, [Ok(5.0), Ok(0.0)]);
    let run = harness.run();
    assert!(blocked_by_cost(&run));

    harness.retry(&run.id, RetryDefinition::Current).unwrap();

    let run = harness.settled(&run.id);
    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    let started = harness.sessions.started.lock().unwrap();
    assert_eq!(started[1].resume.as_deref(), Some("c-s1"));
}

#[test]
fn a_fresh_session_that_had_finished_starts_over_when_retried() {
    let steps = "budgets: { cost_usd: 5 }
steps:
  - id: review
    agent: { fresh_session: true }
  - id: fix
    agent: {}
";
    let readings = [Ok(6.0), Ok(0.0)];
    let (harness, _) = spending(steps, FakeSessions::default(), NEVER, readings);
    let run = harness.run();
    assert!(blocked_by_cost(&run));

    harness
        .retry_from(&run.id, RetryDefinition::Current, Some("review"))
        .unwrap();

    let run = harness.settled(&run.id);
    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    let started = harness.sessions.started.lock().unwrap();
    assert_eq!(started[1].resume, None);
}

#[test]
fn a_session_whose_background_agents_outlive_the_interrupt_is_closed() {
    let sessions = FakeSessions {
        background_agents: true,
        until_interrupted: Mutex::new(Some(TurnEnd::Ended {
            code: None,
            message: None,
        })),
        ..FakeSessions::default()
    };
    let (harness, _) = spending(FIX_AND_REVIEW, sessions, OFTEN, [Ok(5.0)]);

    assert!(blocked_by_cost(&harness.run()));
    assert_eq!(harness.sessions.interrupted.lock().unwrap().len(), 1);
}

#[test]
fn handing_back_an_item_gives_it_another_budget_without_what_its_owner_spent() {
    let readings = [Ok(6.0), Ok(0.0)];
    let (harness, source) = spending(FIX_AND_REVIEW, FakeSessions::default(), NEVER, readings);
    let run = harness.run();
    assert!(blocked_by_cost(&run));

    harness.take_over(&run.id, Duration::ZERO).unwrap();
    harness.hand_back(&run.id, None).unwrap();

    let run = harness.settled(&run.id);
    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    let asked = source.asked.lock().unwrap();
    assert!(asked[1].since_ms >= run.reopened_at_ms.unwrap());
}

#[test]
fn a_turn_that_completes_after_it_is_stopped_does_not_pass_its_step() {
    let sessions = FakeSessions {
        until_interrupted: Mutex::new(Some(replied("Fixed"))),
        ..FakeSessions::default()
    };
    let (harness, _) = spending(FRESH_FIX, sessions, OFTEN, [Ok(5.0)]);

    let run = harness.run();

    assert!(blocked_by_cost(&run));
    assert_eq!(steps(&run), [("fix", 1, StepStatus::Failed)]);
}

#[test]
fn a_fresh_session_stopped_halfway_starts_over_when_an_earlier_step_is_retried() {
    let steps = "budgets: { cost_usd: 5 }
steps:
  - id: fix
    agent: {}
  - id: review
    agent: { fresh_session: true }
";
    let readings = [Ok(0.0), Ok(5.0), Ok(0.0)];
    let sessions = FakeSessions {
        ends: Mutex::new([replied("Fixed")].into()),
        ..stopped_turn()
    };
    let (harness, _) = spending(steps, sessions, OFTEN, readings);
    let run = harness.run();
    assert!(blocked_by_cost(&run));

    harness
        .retry_from(&run.id, RetryDefinition::Current, Some("fix"))
        .unwrap();

    let run = harness.settled(&run.id);
    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    let started = harness.sessions.started.lock().unwrap();
    assert_eq!(started.last().unwrap().resume, None);
}

#[test]
fn a_cost_that_cannot_be_read_does_not_stop_the_run() {
    let unreadable = [Err("locked".to_string())];
    let (harness, source) = spending(FIX_AND_REVIEW, FakeSessions::default(), NEVER, unreadable);

    assert_eq!(harness.run().outcome, Some(RunOutcome::Reported));
    assert_eq!(source.asked.lock().unwrap().len(), 1);
}

#[test]
fn an_executor_without_a_measure_runs_items_with_a_budget() {
    let harness = Harness::routine(FIX_AND_REVIEW, FakeSessions::default());
    assert_eq!(harness.run().outcome, Some(RunOutcome::Reported));
}
