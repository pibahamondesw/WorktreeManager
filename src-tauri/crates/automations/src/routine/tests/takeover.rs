use super::campaign::wait_until;
use super::*;
use crate::actions::cancel::{cancel_run, OWNER_CANCELED};
use crate::actions::intervene::{
    self, hand_back_definition, retry_definition, ItemControl, ItemRef, RetryDefinition,
};
use crate::scheduler::recorded_request;
use crate::store::events::{ItemStatus, StepAttemptState};
use crate::store::{Actor, Decision};

const FIX_AND_REVIEW: &str = "steps:\n  - id: fix\n    agent: {}\n  - id: review\n    agent: {}\n";
const SHIP_THEN_CHECK: &str = "authorization: { allow: [push] }
steps:
  - id: ship
    publish: git.push
  - id: check
    command: [/bin/sh, -c, 'exit 1']
";

pub(super) fn only_item(run_id: &str) -> ItemRef<'_> {
    ItemRef { run_id, item: None }
}

impl Harness {
    pub(super) fn redefine(&self, frontmatter: &str) {
        self.scratch.define(&format!("{TARGET}{frontmatter}"));
    }

    /// Waits for the threads driving the run to end and returns it.
    pub(super) fn settled(&self, run_id: &str) -> RunState {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.executor.owns(run_id) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        self.scratch.store().run("demo", run_id).unwrap()
    }

    pub(super) fn take_over(&self, run_id: &str, wait: Duration) -> Result<ItemControl, String> {
        intervene::take_over(
            &self.scratch.store(),
            &self.executor,
            &self.definition(),
            only_item(run_id),
            wait,
        )
    }

    pub(super) fn hand_back(
        &self,
        run_id: &str,
        note: Option<&str>,
    ) -> Result<ItemControl, String> {
        let store = self.scratch.store();
        let definitions = DirectoryDefinitions(self.scratch.0.join("automations"));
        let current = definitions.current("demo");
        let kept = |text: &str| definitions.kept("demo", text);
        let definition = hand_back_definition(&store, current, "demo", run_id, kept)?;
        intervene::hand_back(
            &store,
            &self.executor,
            &definition,
            only_item(run_id),
            note.map(String::from),
            Actor::User,
            now(),
        )
    }

    pub(super) fn retry(
        &self,
        run_id: &str,
        choice: RetryDefinition,
    ) -> Result<ItemControl, String> {
        self.retry_from(run_id, choice, None)
    }

    pub(super) fn retry_from(
        &self,
        run_id: &str,
        choice: RetryDefinition,
        from: Option<&str>,
    ) -> Result<ItemControl, String> {
        let store = self.scratch.store();
        let definitions = DirectoryDefinitions(self.scratch.0.join("automations"));
        let current = definitions.current("demo");
        let kept = |text: &str| definitions.kept("demo", text);
        let chosen = retry_definition(&store, current, "demo", run_id, choice, kept)?;
        intervene::retry(
            &store,
            &self.executor,
            &chosen,
            only_item(run_id),
            from,
            Actor::Cli,
            now(),
        )
    }
}

fn attempts<'a>(run: &'a RunState, step: &str) -> Vec<&'a StepAttemptState> {
    let steps = &run.items[0].steps;
    steps
        .iter()
        .filter(|attempt| attempt.step == step)
        .collect()
}

#[test]
fn taking_over_a_running_step_pauses_the_item_and_handing_back_goes_on_with_the_note() {
    let (open_gate, gate) = mpsc::channel();
    let sessions = FakeSessions {
        gate: Mutex::new(Some(gate)),
        ..FakeSessions::default()
    };
    let harness = Harness::routine(FIX_AND_REVIEW, sessions);
    let request = harness.claim(false, now());
    harness.executor.execute(request.clone(), None);
    let decision = Decision::now("Keep going".into(), Actor::User);
    while harness.executor.live_turns().steer("demo", &decision) == 0 {
        thread::sleep(Duration::from_millis(10));
    }

    let taken = thread::scope(|scope| {
        let taking = scope.spawn(|| harness.take_over(&request.run_id, Duration::from_secs(10)));
        while harness.sessions.interrupted.lock().unwrap().is_empty() {
            thread::sleep(Duration::from_millis(10));
        }
        open_gate.send(()).unwrap();
        taking.join().unwrap()
    })
    .unwrap();

    assert_eq!(taken.status, ItemStatus::Paused);
    assert_eq!(taken.cause.as_deref(), Some(HUMAN_TAKEOVER));
    assert_eq!(taken.step.as_deref(), Some("fix"));
    assert_eq!(taken.task_id.as_deref(), Some("t1"));
    assert_eq!(taken.conversation_id.as_deref(), Some("c-s1"));
    assert_eq!(*harness.sessions.interrupted.lock().unwrap(), ["s1"]);
    let run = harness.settled(&request.run_id);
    assert_eq!(run.outcome, Some(RunOutcome::NeedsAttention));
    let canceled = attempts(&run, "fix")[0];
    assert_eq!(canceled.status, StepStatus::Canceled);
    assert_eq!(canceled.process_end, Some(ProcessEnd::Killed));
    assert!(attempts(&run, "review").is_empty());
    assert_eq!(*harness.sessions.closed.lock().unwrap(), ["s1"]);

    *harness.sessions.gate.lock().unwrap() = None;
    harness
        .hand_back(&request.run_id, Some("  Keep the fix small  "))
        .unwrap();
    let run = harness.settled(&request.run_id);

    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    assert_eq!(attempts(&run, "fix")[1].status, StepStatus::Succeeded);
    let prompts = harness.prompts();
    assert!(prompts[1].contains("handed it back with this note; follow it:\nKeep the fix small"));
    assert!(!prompts[2].contains("Keep the fix small"));
    let started = harness.sessions.started.lock().unwrap();
    assert_eq!(started[1].resume.as_deref(), Some("c-s1"));
}

#[test]
fn a_step_taken_over_while_its_agent_starts_sends_nothing_until_handed_back() {
    let (open_gate, gate) = mpsc::channel();
    let sessions = FakeSessions {
        start_gate: Mutex::new(Some(gate)),
        ..FakeSessions::default()
    };
    let harness = Harness::routine(FIX_AND_REVIEW, sessions);
    let request = harness.claim(false, now());
    harness.executor.execute(request.clone(), None);
    wait_until(|| harness.sessions.started.lock().unwrap().len() == 1);

    assert!(Executor::take_over(
        &harness.executor,
        "demo",
        &request.run_id,
        "routine"
    ));
    open_gate.send(()).unwrap();
    let run = harness.settled(&request.run_id);

    assert_eq!(run.items[0].cause.as_deref(), Some(HUMAN_TAKEOVER));
    assert!(harness.prompts().is_empty());

    *harness.sessions.start_gate.lock().unwrap() = None;
    harness.hand_back(&request.run_id, None).unwrap();
    let run = harness.settled(&request.run_id);

    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    assert_eq!(harness.sessions.started.lock().unwrap()[1].resume, None);
}

#[test]
fn a_blocked_agent_step_is_taken_over_at_once_and_a_fresh_session_goes_on_in_its_conversation() {
    let blocked = TurnEnd::Ended {
        code: Some(1),
        message: None,
    };
    let harness = Harness::routine(
        "steps:\n  - id: main\n    on_fail: block\n    agent: { fresh_session: true }\n",
        FakeSessions::ending([blocked]),
    );
    let run = harness.run();
    assert_eq!(run.items[0].status, ItemStatus::Blocked);
    assert!(!Executor::take_over(
        &harness.executor,
        "demo",
        &run.id,
        "routine"
    ));

    let taken = harness.take_over(&run.id, Duration::ZERO).unwrap();
    assert_eq!(harness.take_over(&run.id, Duration::ZERO).unwrap(), taken);
    harness.hand_back(&run.id, None).unwrap();
    let run = harness.settled(&run.id);

    assert_eq!(taken.status, ItemStatus::Paused);
    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    assert!(!harness.prompts()[1].contains("handed it back"));
    let started = harness.sessions.started.lock().unwrap();
    assert_eq!(started[1].resume.as_deref(), Some("c-s1"));
    assert_eq!(
        harness.hand_back(&run.id, None).unwrap_err(),
        "Item routine is not taken over"
    );
}

#[test]
fn only_a_running_or_blocked_agent_step_is_taken_over() {
    let harness = Harness::routine(
        "steps:\n  - id: main\n    agent: {}\n  - id: check\n    command: [/bin/sh, -c, 'exit 1']\n",
        FakeSessions::default(),
    );
    let run = harness.run();

    assert_eq!(
        harness.take_over(&run.id, Duration::ZERO).unwrap_err(),
        "Only an agent step can be taken over; item routine is on step check"
    );
    harness.redefine("steps:\n  - id: check\n    agent: {}\n");
    assert_eq!(
        harness.take_over(&run.id, Duration::ZERO).unwrap_err(),
        "Item routine is failed; only a running or blocked item can be taken over"
    );
}

#[test]
fn a_retry_goes_on_from_the_failed_step_on_the_current_or_the_original_definition() {
    let (remote, worktree) = pushable();
    let harness = publishing(SHIP_THEN_CHECK, &worktree);
    let original = harness.hash();
    let run = harness.run();
    assert_eq!(run.items[0].status, ItemStatus::Failed);
    let pushed = git(&remote.0, &["rev-parse", "wtm/demo/branch"]);
    harness.redefine(&SHIP_THEN_CHECK.replace("exit 1", "exit 0"));

    harness.retry(&run.id, RetryDefinition::Original).unwrap();
    let again = harness.settled(&run.id);
    assert_eq!(again.status, RunStatus::Failed);
    assert_eq!(again.retried_hash.as_deref(), Some(original.as_str()));
    assert_eq!(attempts(&again, "check").len(), 2);

    harness.retry(&run.id, RetryDefinition::Current).unwrap();
    let retried = harness.settled(&run.id);

    assert_eq!(retried.status, RunStatus::Completed);
    assert_eq!(retried.retried_hash, Some(harness.hash()));
    assert_eq!(attempts(&retried, "check")[2].status, StepStatus::Succeeded);
    assert_eq!(attempts(&retried, "ship").len(), 1);
    assert_eq!(effects(&retried, "ship"), [EffectStatus::Executed]);
    assert_eq!(git(&remote.0, &["rev-parse", "wtm/demo/branch"]), pushed);
}

#[test]
fn a_retry_gives_an_item_blocked_by_its_repair_budget_a_new_round_from_any_step() {
    let harness = Harness::routine(
        "budgets: { repair_rounds: 1 }
steps:
  - id: implement
    agent: {}
  - id: verify
    command: [/bin/sh, -c, 'exit 1']
    on_fail: { goto: implement, max: repair_rounds }
",
        FakeSessions::default(),
    );
    let run = harness.run();
    let rounds = |run: &RunState| {
        (
            attempts(run, "implement").len(),
            attempts(run, "verify").len(),
        )
    };
    let blocked = |run: &RunState| (run.items[0].status, run.items[0].cause.clone());
    let repair_rounds = || (ItemStatus::Blocked, Some("budget:repair_rounds".into()));
    assert_eq!((rounds(&run), blocked(&run)), ((2, 2), repair_rounds()));

    harness.retry(&run.id, RetryDefinition::Current).unwrap();
    let again = harness.settled(&run.id);
    assert_eq!((rounds(&again), blocked(&again)), ((3, 4), repair_rounds()));

    harness
        .retry_from(&run.id, RetryDefinition::Current, Some("implement"))
        .unwrap();
    let from_implement = harness.settled(&run.id);
    assert_eq!(
        (rounds(&from_implement), blocked(&from_implement)),
        ((5, 6), repair_rounds())
    );
    assert_eq!(
        harness
            .retry_from(&run.id, RetryDefinition::Current, Some("review"))
            .unwrap_err(),
        "The chosen definition has no step review"
    );
}

#[test]
fn a_retried_publish_step_reconciles_the_effects_it_already_executed() {
    let (remote, worktree) = pushable();
    let steps = "authorization: { allow: [push, task_log] }
steps:
  - id: ship
    publish:
      - git.push
      - wtm.task_log: { entry: 'Shipped {item.data.note}' }
";
    let harness = publishing(steps, &worktree);
    let run = harness.run();
    assert_eq!(run.items[0].status, ItemStatus::Failed);
    let pushed = git(&remote.0, &["rev-parse", "wtm/demo/branch"]);
    harness.redefine(&steps.replace(" {item.data.note}", ""));

    harness.retry(&run.id, RetryDefinition::Current).unwrap();
    let retried = harness.settled(&run.id);

    assert_eq!(retried.outcome, Some(RunOutcome::Reported));
    let statuses: Vec<Vec<_>> = attempts(&retried, "ship")
        .iter()
        .map(|attempt| attempt.effects.iter().map(|effect| effect.status).collect())
        .collect();
    assert_eq!(
        statuses,
        [
            vec![EffectStatus::Executed, EffectStatus::Failed],
            vec![EffectStatus::Reconciled, EffectStatus::Executed]
        ]
    );
    assert_eq!(git(&remote.0, &["rev-parse", "wtm/demo/branch"]), pushed);
}

const BLOCKING_THEN_REVIEW: &str = "steps:
  - id: fix
    on_fail: block
    agent: { fresh_session: true, prompt: Fix it }
  - id: review
    agent: { prompt: Review it }
";

/// A routine taken over at `fix`, whose definition then changed what both of its steps ask.
fn taken_over_then_redefined() -> (Harness, RunState) {
    let harness = Harness::routine(
        BLOCKING_THEN_REVIEW,
        FakeSessions::ending([TurnEnd::TimedOut]),
    );
    let run = harness.run();
    harness.take_over(&run.id, Duration::ZERO).unwrap();
    harness.redefine(&BLOCKING_THEN_REVIEW.replace(" it }", " it on the new definition }"));
    (harness, run)
}

#[test]
fn an_item_handed_back_after_its_definition_changed_goes_on_with_the_one_its_run_kept() {
    let (harness, run) = taken_over_then_redefined();

    harness.hand_back(&run.id, Some("Use rebase")).unwrap();
    let run = harness.settled(&run.id);

    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    assert_eq!(run.retried_hash, None);
    let prompts = harness.prompts();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[1].contains("Use rebase"));
    assert!(prompts[2].contains("Review it"));
    assert!(!prompts.concat().contains("on the new definition"));
}

#[test]
fn a_handed_back_item_adopts_the_current_definition_at_its_next_wait_and_keeps_it() {
    let steps = BLOCKING_THEN_REVIEW.replace(
        "  - id: review",
        "  - id: go\n    wait: { signal: deploy }\n  - id: review",
    );
    let harness = Harness::routine(&steps, FakeSessions::ending([TurnEnd::TimedOut]));
    let run = harness.run();
    harness.take_over(&run.id, Duration::ZERO).unwrap();
    harness.redefine(&steps.replace(" it }", " it on the new definition }"));
    harness.hand_back(&run.id, None).unwrap();
    assert_eq!(
        harness.settled(&run.id).items[0].status,
        ItemStatus::Waiting
    );

    harness.executor.wake_ready();
    let adopted = harness.settled(&run.id);

    assert_eq!(adopted.adopted_hash, Some(harness.hash()));
    let store = harness.scratch.store();
    let kept = store.kept_definition("demo", &harness.hash()).unwrap();
    assert!(kept.unwrap().contains("Review it on the new definition"));
}

#[test]
fn a_taken_over_item_retried_on_the_current_definition_goes_on_in_its_conversation() {
    let (harness, run) = taken_over_then_redefined();

    harness.retry(&run.id, RetryDefinition::Current).unwrap();
    let run = harness.settled(&run.id);

    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    assert_eq!(run.items[0].cost_resets, 1);
    let prompts = harness.prompts();
    assert!(prompts[1].contains("Fix it on the new definition"));
    assert!(prompts[2].contains("Review it on the new definition"));
    let started = harness.sessions.started.lock().unwrap();
    assert_eq!(started[1].resume.as_deref(), Some("c-s1"));
}

#[test]
fn without_the_kept_definition_a_hand_back_points_to_the_retry_that_works() {
    let (harness, run) = taken_over_then_redefined();
    let kept = harness.scratch.0.join("data/automations/demo/definitions");
    fs::remove_dir_all(kept).unwrap();

    assert_eq!(
        harness.hand_back(&run.id, None).unwrap_err(),
        format!(
            "demo changed and the definition run {} goes on with was not kept; retry the item on \
             the current definition instead",
            run.id
        )
    );
    harness.retry(&run.id, RetryDefinition::Current).unwrap();
    let run = harness.settled(&run.id);

    assert_eq!(run.outcome, Some(RunOutcome::Reported));
}

#[test]
fn a_handed_back_item_whose_kept_definition_is_gone_on_resuming_fails_open_to_retry() {
    let (harness, run) = taken_over_then_redefined();
    let store = harness.scratch.store();
    let handed_back = RunEvent::ItemHandedBack {
        item: ROUTINE_ITEM.into(),
        note: None,
        by: Actor::User,
        awaiting_slot: false,
    };
    let writer = store.writer("demo").unwrap();
    writer.append(&run.id, &RunEvent::Reopened).unwrap();
    writer.append(&run.id, &handed_back).unwrap();
    drop(writer);
    fs::remove_dir_all(harness.scratch.0.join("data/automations/demo/definitions")).unwrap();
    let request = recorded_request("demo", &store.run("demo", &run.id).unwrap()).unwrap();

    harness
        .executor
        .resume_run(&request, &[ROUTINE_ITEM.to_string()])
        .unwrap();

    let failed = store.run("demo", &run.id).unwrap();
    assert_eq!(
        failed.failure_reason,
        Some(FailureReason::DefinitionChanged)
    );
    assert_eq!(failed.items[0].status, ItemStatus::Failed);
    harness.retry(&run.id, RetryDefinition::Current).unwrap();
    assert_eq!(harness.settled(&run.id).outcome, Some(RunOutcome::Reported));
}

#[test]
fn a_run_goes_on_when_its_definition_cannot_be_kept() {
    let harness = Harness::routine("", FakeSessions::default());
    let taken = harness.scratch.0.join("data/automations/demo/definitions");
    fs::create_dir_all(taken.parent().unwrap()).unwrap();
    fs::write(&taken, "not a folder").unwrap();

    assert_eq!(harness.run().status, RunStatus::Completed);
}

#[test]
fn canceling_a_test_run_interrupts_its_agent_turn_and_leaves_the_automation_state_alone() {
    let (open_gate, gate) = mpsc::channel();
    let sessions = FakeSessions {
        gate: Mutex::new(Some(gate)),
        ..FakeSessions::default()
    };
    let harness = Harness::routine(FIX_AND_REVIEW, sessions);
    let before = harness.automation();
    let request = harness.claim(true, now());
    harness.executor.execute(request.clone(), None);
    let decision = Decision::now("Keep going".into(), Actor::User);
    while harness.executor.live_turns().steer("demo", &decision) == 0 {
        thread::sleep(Duration::from_millis(10));
    }

    let store = harness.scratch.store();
    let canceled = cancel_run(&store, &harness.executor, "demo", &request.run_id).unwrap();
    assert_eq!(canceled.items, ["routine"]);
    assert_eq!(*harness.sessions.interrupted.lock().unwrap(), ["s1"]);
    open_gate.send(()).unwrap();

    let run = harness.settled(&request.run_id);
    assert_eq!(run.status, RunStatus::Canceled);
    assert_eq!(run.items[0].status, ItemStatus::Canceled);
    assert_eq!(run.items[0].cause.as_deref(), Some(OWNER_CANCELED));
    let fix = attempts(&run, "fix")[0];
    assert_eq!(fix.status, StepStatus::Canceled);
    assert_eq!(fix.process_end, Some(ProcessEnd::Killed));
    assert!(attempts(&run, "review").is_empty());
    assert_eq!(*harness.sessions.closed.lock().unwrap(), ["s1"]);
    assert_eq!(harness.automation(), before);
}
