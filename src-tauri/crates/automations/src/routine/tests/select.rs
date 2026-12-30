//! Routines whose `select` step takes each run's item from a queue.

use std::sync::Arc;

use super::campaign::{by_branch, wait_until, CAMPAIGN};
use super::*;
use crate::actions::intervene::RetryDefinition;
use crate::actions::{self, Refill};
use crate::selector::{OpenPullRequest, OpenPullRequests};
use wtm_base::agent_session::{AgentBlock, BlockKind};
use wtm_base::service::{Service, ServiceError};
use wtm_base::test_support::write_executable;

const TASKLESS: &str = "target: { workspace: Acme, repos: [rails], task: none }\nagent: { id: claude }\ntrigger: { capacity: true }\nconcurrency: { max_runs: 100 }\n";
const TAKE: &str =
    "steps:\n  - id: take\n    select: { run: [scripts/select.sh], exclusive_on: [files] }\n    timeout: 1m\n";
const WORK: &str = "  - id: work\n    command: [/bin/sh, -c, 'test \"$WTM_ITEM_ID\" = \"$1\"', sh, '{steps.take.result.id}']\n";
const GO: &str = "  - id: go\n    wait: { signal: deploy }\n";
const ITEMS_AB: &str = r#"{"items":[{"id":"a","version":"1"},{"id":"b","version":"1"}]}"#;

impl Harness {
    fn queueing(extra: &str, steps: &str, items: &str) -> Self {
        let harness = Self::new(
            &format!("{TASKLESS}{extra}{TAKE}{steps}"),
            by_branch(None),
            FakeSessions::default(),
        );
        harness.selector_printing(items);
        harness.save(enabled_with_failures(0));
        harness
    }

    fn runs(&self) -> Vec<RunState> {
        let store = self.scratch.store();
        let _no_run_half_created = store.writer("demo").unwrap();
        let mut ids = store.run_ids("demo").unwrap();
        ids.sort_unstable();
        ids.iter()
            .map(|id| store.run("demo", id).unwrap())
            .collect()
    }

    fn settled_runs(&self) -> Vec<RunState> {
        wait_until(|| self.executor.in_flight.lock().unwrap().is_empty());
        self.runs()
    }

    fn worked_on(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .settled_runs()
            .iter()
            .filter_map(|run| Some(run.items.first()?.defined.as_ref()?.id.clone()))
            .collect();
        ids.sort_unstable();
        ids
    }

    fn refill(&self) -> Refill {
        let store = self.scratch.store();
        actions::refill(&store, &self.executor, &self.definition(), now()).unwrap()
    }
}

pub(super) fn found_nothing(run: &RunState) -> Option<&str> {
    let nothing = run.outcome == Some(RunOutcome::Noop);
    assert!(nothing, "{run:?}");
    run.items[0].steps[0].cause.as_deref()
}

#[test]
fn each_run_takes_an_item_until_the_queue_has_none_left() {
    let harness = Harness::queueing("", WORK, ITEMS_AB);

    let first = harness.run();

    assert_eq!(first.outcome, Some(RunOutcome::Reported));
    assert_eq!(harness.worked_on(), ["a", "b"]);
    let runs = harness.runs();
    assert_eq!(runs.len(), 3);
    assert_eq!(
        found_nothing(&runs[2]),
        Some("the 2 items in the queue are done or in progress")
    );
}

#[test]
fn an_item_that_waits_frees_its_slot_for_the_next() {
    let harness = Harness::queueing("pools: { active: 1 }\n", GO, ITEMS_AB);

    harness.run();

    assert_eq!(harness.worked_on(), ["a", "b"]);
    let waiting = |run: &&RunState| run.items[0].status == ItemStatus::Waiting;
    assert_eq!(harness.runs().iter().filter(waiting).count(), 2);
}

#[test]
fn the_active_pool_fills_while_the_items_are_on_a_step() {
    let steps = "  - id: work\n    command: [/bin/sh, -c, 'while [ ! -e \"$0\" ]; do sleep 0.02; done', '{vars.gate}']\n";
    let gate = std::env::temp_dir().join(format!("wtm-gate-{}", uuid::Uuid::new_v4()));
    let extra = format!(
        "pools: {{ active: 2 }}\nvariables: {{ gate: {{ type: string, default: {} }} }}\n",
        gate.display()
    );
    let items =
        r#"{"items":[{"id":"a","version":"1"},{"id":"b","version":"1"},{"id":"c","version":"1"}]}"#;
    let harness = Harness::queueing(&extra, steps, items);
    let request = harness.claim(false, now());

    harness.executor.execute(request, None);

    let taken = |run: &RunState| {
        run.items
            .first()
            .is_some_and(|item| item.defined.is_some() && item.phase.as_deref() == Some("work"))
    };
    wait_until(|| harness.runs().iter().filter(|run| taken(run)).count() == 2);
    assert_eq!(harness.refill(), Refill::Idle);
    fs::write(&gate, "").unwrap();
    wait_until(|| harness.runs().len() == 4);
    assert_eq!(harness.worked_on(), ["a", "b", "c"]);
    let _ = fs::remove_file(gate);
}

#[test]
fn only_one_run_chooses_for_a_freed_slot() {
    let harness = Harness::queueing("", WORK, ITEMS_AB);
    harness.claim(false, now());

    assert_eq!(harness.refill(), Refill::Busy);
}

#[test]
fn a_paused_routine_takes_nothing_for_a_freed_slot() {
    let harness = Harness::queueing("", WORK, ITEMS_AB);
    harness.save(AutomationState::default());

    assert_eq!(harness.refill(), Refill::Idle);
    harness.run();

    assert_eq!(harness.worked_on(), ["a"]);
    assert_eq!(harness.runs().len(), 1);
}

#[test]
fn a_slot_freed_while_a_run_chose_is_filled_when_it_finds_nothing() {
    let harness = Harness::queueing("", WORK, r#"{"items":[]}"#);
    let pending = harness.executor.refills_pending.clone();
    pending.lock().unwrap().insert("demo".into());

    harness.run();

    let runs = harness.settled_runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(found_nothing(&runs[1]), Some("the queue is empty"));
    assert!(pending.lock().unwrap().is_empty());
}

#[test]
fn a_failing_queue_fails_the_step_and_starts_no_other_run() {
    let harness = Harness::queueing("", WORK, "nonsense");

    let run = harness.run();

    assert_eq!(run.failure_reason, Some(FailureReason::StepFailed));
    let cause = run.items[0].steps[0].cause.clone().unwrap();
    assert!(cause.starts_with("selector output: "), "{cause}");
    assert_eq!(harness.settled_runs().len(), 1);
    assert_eq!(harness.automation().consecutive_failures, 1);
}

#[test]
fn a_test_run_takes_an_item_and_starts_no_other() {
    let harness = Harness::queueing("", WORK, ITEMS_AB);

    let run = harness.run_with(true, None);

    assert_eq!(run.outcome, Some(RunOutcome::Reported));
    assert_eq!(harness.settled_runs().len(), 1);
    assert_eq!(harness.automation().cursor, None);
    assert_eq!(harness.worked_on(), ["a"]);
}

#[test]
fn an_item_taken_before_the_app_quit_is_the_one_the_run_goes_on_with() {
    let harness = Harness::queueing("", GO, ITEMS_AB);
    let run = harness.run();
    let store = harness.scratch.store();
    let interrupted: Vec<RunEvent> = store
        .events("demo", &run.id)
        .unwrap()
        .into_iter()
        .map(|logged| logged.event)
        .take_while(|event| !matches!(event, RunEvent::StepOutput { .. }))
        .collect();
    assert!(matches!(
        interrupted.last(),
        Some(RunEvent::ItemDefined { .. })
    ));
    wait_until(|| harness.executor.in_flight.lock().unwrap().is_empty());
    let request = harness.claim(false, now());
    let writer = store.writer("demo").unwrap();
    for event in interrupted.into_iter().skip(1) {
        writer.append(&request.run_id, &event).unwrap();
    }
    for event in [
        RunEvent::ItemInterrupted {
            item: ROUTINE_ITEM.into(),
        },
        RunEvent::Interrupted,
    ] {
        writer.append(&request.run_id, &event).unwrap();
    }
    drop(writer);

    let restarted = harness.rearmed(&request.run_id);

    let resumed = harness.state_of(&request);
    assert_eq!(resumed.items[0].status, ItemStatus::Waiting);
    assert_eq!(resumed.items[0].defined.as_ref().unwrap().id, "a");
    let taken = |logged: &&LoggedEvent| matches!(logged.event, RunEvent::ItemDefined { .. });
    let events = store.events("demo", &request.run_id).unwrap();
    assert_eq!(events.iter().filter(taken).count(), 1);
    wait_until(|| restarted.in_flight.lock().unwrap().is_empty());
}

#[test]
fn a_run_retried_from_its_select_step_takes_an_item_again() {
    let fails = "  - id: work\n    command: [/usr/bin/false]\n";
    let harness = Harness::queueing("", fails, r#"{"items":[{"id":"a","version":"1"}]}"#);
    harness.save(AutomationState::default());
    let failed = harness.run();
    assert_eq!(failed.status, RunStatus::Failed);

    harness
        .retry_from(&failed.id, RetryDefinition::Current, Some("take"))
        .unwrap();

    wait_until(|| harness.state(&failed.id).items[0].steps.len() == 4);
    wait_until(|| !harness.executor.owns(&failed.id));
    assert_eq!(harness.worked_on(), ["a"]);
}

struct NoPullRequests(ServiceError);

impl OpenPullRequests for NoPullRequests {
    fn open(&self, _: &[String]) -> Result<Vec<OpenPullRequest>, ServiceError> {
        Err(self.0.clone())
    }
}

#[test]
fn a_github_failure_that_may_pass_does_not_count_as_a_failure() {
    let mut harness = Harness::queueing("", WORK, ITEMS_AB);
    let unreachable = ServiceError::unreachable(Service::Github, "GitHub is unreachable".into());
    harness.executor.pull_requests = Arc::new(NoPullRequests(unreachable));

    let run = harness.run();

    assert_eq!(found_nothing(&run), Some("GitHub is unreachable"));
    assert_eq!(harness.automation().consecutive_failures, 0);
}

const AGENT_TAKES: &str = "steps:\n  - id: take\n    select: { agent: { prompt: Pick the next issue. } }\n  - id: work\n    agent: {}\n";

fn choosing(end: TurnEnd) -> Harness {
    let harness = Harness::new(
        &format!("{TASKLESS}{AGENT_TAKES}"),
        by_branch(None),
        FakeSessions::ending([end]),
    );
    harness.save(enabled_with_failures(0));
    harness
}

#[test]
fn an_agent_chooses_the_item_as_the_step_s_attempt() {
    let selection = json!({
        "items": [{ "id": "ENG-1", "version": "1", "title": "First", "data": "{}" }],
        "cursor": null
    });
    let harness = choosing(replied(&selection.to_string()));

    let run = harness.run();

    let item = &run.items[0];
    assert_eq!(item.defined.as_ref().unwrap().id, "ENG-1");
    assert_eq!(item.steps[0].session_id.as_deref(), Some("s1"));
    assert_eq!(item.steps[0].result.as_ref().unwrap()["id"], "ENG-1");
    let launched = harness.sessions.started.lock().unwrap();
    assert!(launched[0].read_only && launched[0].task_tab.is_none());
    drop(launched);
    assert!(harness.prompts()[0].starts_with("Pick the next issue."));
    harness.settled_runs();
}

#[test]
fn a_run_takes_nothing_while_its_agent_is_out_of_service() {
    let block = AgentBlock {
        kind: BlockKind::UsageLimit,
        message: "limit reached".into(),
        renews_at: None,
    };
    let harness = choosing(TurnEnd::Blocked(block));

    let refused = harness.run();
    let held = harness.run();

    assert_eq!(
        found_nothing(&refused),
        Some("no agent to work: usage_limit")
    );
    assert!(found_nothing(&held).is_some());
    assert_eq!(harness.sessions.started.lock().unwrap().len(), 1);
    harness.executor.refill("demo");
    assert_eq!(harness.settled_runs().len(), 2);
}

#[test]
fn a_campaign_s_items_free_slots_for_the_routine_it_became() {
    let steps = "pools: { active: 1 }\nsteps:\n  - id: work\n    command: [/bin/sh, -c, 'while [ ! -e \"$0\" ]; do sleep 0.02; done', '{vars.gate}']\n";
    let gate = std::env::temp_dir().join(format!("wtm-gate-{}", uuid::Uuid::new_v4()));
    let variables = format!(
        "variables: {{ gate: {{ type: string, default: {} }} }}\n",
        gate.display()
    );
    let tasks = by_branch(Some(std::env::temp_dir()));
    let campaign = Harness::new(
        &format!("{CAMPAIGN}{variables}{steps}"),
        tasks,
        FakeSessions::default(),
    );
    campaign.selector_printing(ITEMS_AB);
    campaign.save(enabled_with_failures(0));
    campaign
        .executor
        .execute(campaign.claim(false, now()), None);
    wait_until(|| {
        let runs = campaign.runs();
        let first = runs[0].items.first();
        first.is_some_and(|item| item.phase.as_deref() == Some("work"))
    });
    campaign
        .scratch
        .define(&format!("{TASKLESS}pools: {{ active: 1 }}\n{TAKE}{WORK}"));
    assert_eq!(campaign.refill(), Refill::Idle);

    fs::write(&gate, "").unwrap();

    wait_until(|| campaign.runs().len() == 3);
    assert_eq!(campaign.worked_on(), ["b"]);
    let _ = fs::remove_file(gate);
}

const ITEM_A: &str = r#"{"items":[{"id":"a","version":"1"}]}"#;

#[test]
fn an_item_that_always_fails_pauses_the_routine_though_other_runs_find_nothing() {
    let fails = "  - id: work\n    command: [/usr/bin/false]\n";
    let harness = Harness::queueing("pools: { active: 2 }\n", fails, ITEM_A);

    harness.run();

    let state = || harness.scratch.store().state("demo").unwrap();
    wait_until(|| !state().enabled);
    let failed = harness.settled_runs();
    let failed = failed.iter().filter(|run| run.status == RunStatus::Failed);
    let one_more_was_already_choosing = 4;
    assert!((3..=one_more_was_already_choosing).contains(&failed.count()));
    assert_eq!(state().pause_reason, Some(PauseReason::Auto));
}

#[test]
fn a_run_is_not_retried_on_an_item_another_run_took() {
    let ready = "  - id: work\n    command: [scripts/ready.sh]\n";
    let harness = Harness::queueing("", &format!("{ready}{GO}"), ITEM_A);
    harness.save(AutomationState::default());
    let script = harness.folder().join("scripts/ready.sh");
    write_executable(&script, "#!/bin/sh\nexit 1\n");
    let failed = harness.run();
    assert_eq!(failed.status, RunStatus::Failed);
    write_executable(&script, "#!/bin/sh\nexit 0\n");
    let holding = harness.run();
    assert_eq!(holding.items[0].status, ItemStatus::Waiting);
    let retry = || harness.retry(&failed.id, RetryDefinition::Current);
    let refused = format!("Run {} took item a since; go on with that one", holding.id);

    assert_eq!(retry(), Err(refused.clone()));

    wait_until(|| harness.executor.in_flight.lock().unwrap().is_empty());
    harness.signal(&holding.id, "go", None, json!({})).unwrap();
    harness.executor.wake_ready();
    wait_until(|| harness.state(&holding.id).status == RunStatus::Completed);
    assert_eq!(retry(), Err(refused));
    assert_eq!(harness.state(&failed.id).status, RunStatus::Failed);
}
