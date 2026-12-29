use super::*;
use crate::actions::archive;
use crate::actions::intervene::{
    automation_hand_back, automation_retry, automation_take_over, start_items_due_a_slot,
    ItemControl, ItemRequest, RetryDefinition,
};
use crate::routine::HUMAN_TAKEOVER;
use crate::store::events::{FailureReason, ItemState, ItemStatus, RunOutcome, AWAITING_SLOT};
use sha2::Digest;
use std::collections::BTreeMap;

const STEPS: &str =
    "steps:\n  - id: fix\n    agent: {}\n  - id: check\n    command: [/bin/sh, -c, 'exit 1']\n";

fn created(item: &str) -> RunEvent {
    RunEvent::ItemCreated {
        item: item.into(),
        version: "1".into(),
        title: None,
        data: Default::default(),
    }
}

fn moved(item: &str, status: ItemStatus, phase: Option<&str>) -> RunEvent {
    RunEvent::ItemStatus {
        item: item.into(),
        status,
        phase: phase.map(String::from),
        stage: None,
        cause: None,
        counter: None,
    }
}

fn routine_with(item: Vec<RunEvent>) -> Vec<RunEvent> {
    let task = RunEvent::TaskResolved {
        task_id: "t1".into(),
        created: true,
        item: None,
    };
    [vec![task, RunEvent::Started, created("routine")], item].concat()
}

fn failed_at(step: &str) -> Vec<RunEvent> {
    routine_with(vec![
        moved("routine", ItemStatus::Failed, Some(step)),
        RunEvent::Failed {
            reason: FailureReason::StepFailed,
        },
    ])
}

fn request(run_id: &str, item: Option<&str>, by: Actor) -> ItemRequest {
    serde_json::from_value(json!({ "runId": run_id, "item": item, "by": by })).unwrap()
}

impl Harness {
    fn hash(&self) -> String {
        valid_definition(self.app.handle(), "demo").unwrap().hash
    }

    /// A run of `demo` claimed on the definition with `hash`, with `events` after its claim.
    fn recorded(&self, hash: Option<String>, events: &[RunEvent]) -> String {
        self.claimed(hash, false, events)
    }

    fn recorded_test(&self, events: &[RunEvent]) -> String {
        self.claimed(Some(self.hash()), true, events)
    }

    fn claimed(&self, hash: Option<String>, test: bool, events: &[RunEvent]) -> String {
        let writer = self.scratch.store().writer("demo").unwrap();
        let trigger = RunTrigger {
            source: RunSource::Manual,
            trigger_key: format!("manual:{}", uuid::Uuid::new_v4()),
            scheduled_for: None,
            definition_hash: hash,
            test,
            task_id: None,
        };
        let (Claim::Created(run_id) | Claim::Existing(run_id)) = writer.claim(trigger).unwrap();
        for event in events {
            writer.append(&run_id, event).unwrap();
        }
        run_id
    }

    fn take_over(&self, target: ItemRequest) -> Result<ItemControl, String> {
        let engine = self.app.state::<AutomationEngine>();
        tauri::async_runtime::block_on(automation_take_over(
            self.app.handle().clone(),
            engine,
            target,
        ))
    }

    fn hand_back(&self, target: ItemRequest, note: Option<&str>) -> Result<ItemControl, String> {
        let engine = self.app.state::<AutomationEngine>();
        tauri::async_runtime::block_on(automation_hand_back(
            self.app.handle().clone(),
            engine,
            target,
            note.map(String::from),
        ))
    }

    fn retry(&self, target: ItemRequest, choice: RetryDefinition) -> Result<ItemControl, String> {
        self.retry_from(target, choice, None)
    }

    fn retry_from(
        &self,
        target: ItemRequest,
        choice: RetryDefinition,
        from: Option<&str>,
    ) -> Result<ItemControl, String> {
        let engine = self.app.state::<AutomationEngine>();
        tauri::async_runtime::block_on(automation_retry(
            self.app.handle().clone(),
            engine,
            target,
            choice,
            from.map(String::from),
        ))
    }

    fn driven_again(&self) -> Vec<(RunRequest, Vec<String>)> {
        std::mem::take(&mut self.executor.3.lock().unwrap())
    }

    fn append(&self, run_id: &str, event: &RunEvent) {
        let writer = self.scratch.store().writer("demo").unwrap();
        writer.append(run_id, event).unwrap();
    }

    fn item(&self, run_id: &str, item: &str) -> ItemState {
        let run = self.scratch.store().run("demo", run_id).unwrap();
        run.items
            .into_iter()
            .find(|state| state.id == item)
            .unwrap()
    }

    fn start_items_due_a_slot(&self) {
        let store = self.scratch.store();
        start_items_due_a_slot(&store, self.executor.as_ref(), &self.campaign(), now()).unwrap();
    }

    fn events(&self, run_id: &str) -> Vec<RunEvent> {
        let events = self.scratch.store().events("demo", run_id).unwrap();
        events.into_iter().map(|logged| logged.event).collect()
    }
}

#[test]
fn item_actions_find_the_automation_of_the_run_and_act_for_the_owner_only() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let running = harness.recorded(
        Some(harness.hash()),
        &routine_with(vec![moved("routine", ItemStatus::Active, Some("fix"))]),
    );

    assert_eq!(
        harness.take_over(request(&running, None, Actor::User)),
        Err("Item routine is not running in this app".into())
    );
    let refused = "Only the engine pauses an automation automatically";
    assert_eq!(
        harness.take_over(request(&running, None, Actor::Auto)),
        Err(refused.into())
    );
    assert_eq!(
        harness.hand_back(request(&running, None, Actor::Auto), None),
        Err(refused.into())
    );
    assert_eq!(
        harness.retry(
            request(&running, None, Actor::Auto),
            RetryDefinition::Current
        ),
        Err(refused.into())
    );
}

#[test]
fn an_item_of_an_archived_automation_is_not_retried() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let failed = harness.recorded(Some(harness.hash()), &failed_at("check"));
    let store = harness.scratch.store();
    archive::archive(&store, "demo", Actor::User, &[], false).unwrap();

    assert_eq!(
        harness.retry(
            request(&failed, None, Actor::User),
            RetryDefinition::Current
        ),
        Err("demo is archived; unarchive it first".into())
    );
    assert!(harness.driven_again().is_empty());
}

#[test]
fn a_blocked_item_taken_over_is_handed_back_with_its_run_reopened() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let run_id = harness.recorded(
        Some(harness.hash()),
        &routine_with(vec![
            moved("routine", ItemStatus::Blocked, Some("fix")),
            RunEvent::Completed {
                outcome: RunOutcome::NeedsAttention,
            },
        ]),
    );

    let named = json!({ "name": "demo", "runId": run_id, "item": "routine", "by": "user" });
    let taken = harness
        .take_over(serde_json::from_value(named).unwrap())
        .unwrap();
    assert_eq!(
        (
            taken.status,
            taken.cause.as_deref(),
            taken.task_id.as_deref()
        ),
        (ItemStatus::Paused, Some(HUMAN_TAKEOVER), Some("t1"))
    );
    harness.executor.2.lock().unwrap().push(run_id.clone());
    assert_eq!(
        harness.hand_back(request(&run_id, None, Actor::Cli), Some("x")),
        Err(format!("Run {run_id} is still stopping; try again"))
    );
    harness.executor.2.lock().unwrap().clear();
    let handed = harness
        .hand_back(request(&run_id, None, Actor::Cli), Some(" Use the API "))
        .unwrap();

    assert_eq!(handed.status, ItemStatus::Queued);
    let events = harness.events(&run_id);
    assert_eq!(
        events[events.len() - 2..],
        [
            RunEvent::Reopened,
            RunEvent::ItemHandedBack {
                item: "routine".into(),
                note: Some("Use the API".into()),
                by: Actor::Cli,
                awaiting_slot: false,
            }
        ]
    );
    let run = harness.scratch.store().run("demo", &run_id).unwrap();
    assert_eq!((run.status, run.outcome), (RunStatus::Running, None));
    let driven = harness.driven_again();
    assert_eq!(driven[0].1, ["routine"]);
    assert_eq!(driven[0].0.definition_hash, harness.hash());
}

#[test]
fn a_retry_pins_the_chosen_definition_and_goes_on_from_the_step_that_failed() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let kept = format!("---\nschema: 1\nname: demo\n{TARGET}steps:\n  - id: check\n    agent: {{}}\n---\nOlder work.\n");
    let original = format!("{:x}", sha2::Sha256::digest(kept.as_bytes()));
    let store = harness.scratch.store();
    store.keep_definition("demo", &original, &kept).unwrap();
    let run_id = harness.recorded(Some(original.clone()), &failed_at("check"));

    let retried = harness
        .retry(
            request(&run_id, None, Actor::User),
            RetryDefinition::Original,
        )
        .unwrap();

    assert_eq!(
        (retried.status, retried.step.as_deref()),
        (ItemStatus::Queued, Some("check"))
    );
    let run = store.run("demo", &run_id).unwrap();
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.retried_hash.as_deref(), Some(original.as_str()));
    assert_eq!(harness.driven_again()[0].0.definition_hash, original);

    let unchanged = harness.recorded(Some(harness.hash()), &failed_at("check"));
    let on_current = harness.retry(
        request(&unchanged, None, Actor::User),
        RetryDefinition::Original,
    );
    assert_eq!(on_current.unwrap().step.as_deref(), Some("check"));
    let unknown = harness.recorded(Some(harness.hash()), &failed_at("gone"));
    assert_eq!(
        harness.retry(
            request(&unknown, None, Actor::User),
            RetryDefinition::Current
        ),
        Err("The chosen definition has no step gone".into())
    );
    let unstarted = harness.recorded(
        Some(harness.hash()),
        &routine_with(vec![moved("routine", ItemStatus::Failed, None)]),
    );
    let first = harness.retry(
        request(&unstarted, None, Actor::User),
        RetryDefinition::Current,
    );
    assert_eq!(first.unwrap().step.as_deref(), Some("fix"));
    let past_deadline = harness.recorded(
        Some(harness.hash()),
        &routine_with(vec![
            moved("routine", ItemStatus::Active, Some("check")),
            RunEvent::Failed {
                reason: FailureReason::Deadline,
            },
        ]),
    );
    let reopened = harness.retry(
        request(&past_deadline, None, Actor::User),
        RetryDefinition::Current,
    );
    assert_eq!(reopened.unwrap().status, ItemStatus::Queued);
}

#[test]
fn a_taskless_routine_run_that_failed_leaves_its_item_open_to_retry() {
    let taskless = "target: { workspace: Acme, task: none }\nagent: { id: claude }\n";
    let harness = Harness::new(&format!("{taskless}{STEPS}"));
    let past_deadline = harness.recorded(
        Some(harness.hash()),
        &[
            RunEvent::Started,
            created("routine"),
            moved("routine", ItemStatus::Active, Some("check")),
            RunEvent::Failed {
                reason: FailureReason::Deadline,
            },
        ],
    );

    let reopened = harness.retry(
        request(&past_deadline, None, Actor::User),
        RetryDefinition::Current,
    );

    assert_eq!(reopened.unwrap().status, ItemStatus::Queued);
}

#[test]
fn a_routine_run_with_a_task_that_never_had_it_leaves_nothing_open_to_retry() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let run_id = harness.recorded(
        Some(harness.hash()),
        &[
            RunEvent::Started,
            created("routine"),
            moved("routine", ItemStatus::Active, Some("check")),
            RunEvent::Failed {
                reason: FailureReason::Deadline,
            },
        ],
    );

    let refused = harness.retry(
        request(&run_id, None, Actor::User),
        RetryDefinition::Current,
    );

    assert!(refused
        .unwrap_err()
        .contains("only a failed, blocked or taken-over item"));
}

fn counted(status: ItemStatus, cause: Option<&str>, counter: Option<&str>) -> RunEvent {
    RunEvent::ItemStatus {
        item: "routine".into(),
        status,
        phase: Some("check".into()),
        stage: None,
        cause: cause.map(String::from),
        counter: counter.map(String::from),
    }
}

/// A routine item that went around `retries:check` once and `budget:repair_rounds` twice and
/// then stopped as `last`.
fn repaired_then(last: RunEvent) -> Vec<RunEvent> {
    routine_with(vec![
        counted(ItemStatus::Active, None, Some("retries:check")),
        counted(ItemStatus::Active, None, Some(REPAIR_ROUNDS)),
        counted(ItemStatus::Active, None, Some(REPAIR_ROUNDS)),
        last,
        RunEvent::Completed {
            outcome: RunOutcome::NeedsAttention,
        },
    ])
}

const REPAIR_ROUNDS: &str = "budget:repair_rounds";
const ACTIVE_TIME: &str = "budget:active_time";
const COST: &str = "budget:cost_usd";

#[test]
fn a_retry_resets_only_the_counter_that_blocked_the_item_and_records_it() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let store = harness.scratch.store();
    let retried = |last: RunEvent| {
        let run_id = harness.recorded(Some(harness.hash()), &repaired_then(last));
        harness
            .retry(
                request(&run_id, None, Actor::User),
                RetryDefinition::Current,
            )
            .unwrap();
        let reset = match harness.events(&run_id).last() {
            Some(RunEvent::ItemRetried { reset_counter, .. }) => reset_counter.clone(),
            other => panic!("expected a retry, got {other:?}"),
        };
        let run = store.run("demo", &run_id).unwrap();
        (reset, run.items[0].counters.clone())
    };
    let kept = BTreeMap::from([("retries:check".into(), 1), (REPAIR_ROUNDS.into(), 2)]);

    assert_eq!(
        retried(counted(ItemStatus::Blocked, Some(REPAIR_ROUNDS), None)),
        (
            Some(REPAIR_ROUNDS.into()),
            [("retries:check".into(), 1)].into()
        )
    );
    assert_eq!(
        retried(counted(ItemStatus::Blocked, Some("step:check"), None)),
        (None, kept.clone())
    );
    assert_eq!(
        retried(counted(ItemStatus::Failed, Some(REPAIR_ROUNDS), None)),
        (None, kept)
    );
}

#[test]
fn a_retry_resets_the_active_time_only_of_an_item_it_blocked() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let resets_active_time = |status: ItemStatus, cause: &str| {
        let run_id = harness.recorded(
            Some(harness.hash()),
            &repaired_then(counted(status, Some(cause), None)),
        );
        harness
            .retry(
                request(&run_id, None, Actor::User),
                RetryDefinition::Current,
            )
            .unwrap();
        match harness.events(&run_id).last() {
            Some(RunEvent::ItemRetried {
                reset_active_time, ..
            }) => *reset_active_time,
            other => panic!("expected a retry, got {other:?}"),
        }
    };

    assert!(resets_active_time(ItemStatus::Blocked, ACTIVE_TIME));
    assert!(!resets_active_time(ItemStatus::Blocked, REPAIR_ROUNDS));
    assert!(!resets_active_time(ItemStatus::Failed, ACTIVE_TIME));
}

#[test]
fn a_retry_gives_another_cost_budget_only_to_an_item_that_spent_its_own() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let cost_resets = |status: ItemStatus, cause: &str| {
        let run_id = harness.recorded(
            Some(harness.hash()),
            &repaired_then(counted(status, Some(cause), None)),
        );
        harness
            .retry(
                request(&run_id, None, Actor::User),
                RetryDefinition::Current,
            )
            .unwrap();
        let run = harness.scratch.store().run("demo", &run_id).unwrap();
        run.items[0].cost_resets
    };

    assert_eq!(cost_resets(ItemStatus::Blocked, COST), 1);
    assert_eq!(cost_resets(ItemStatus::Blocked, ACTIVE_TIME), 0);
    assert_eq!(cost_resets(ItemStatus::Failed, COST), 0);
}

#[test]
fn a_retry_logged_before_active_time_resets_reads_as_keeping_it() {
    let logged = json!({
        "type": "item_retried",
        "item": "routine",
        "step": "check",
        "definition_hash": "hash",
        "by": "user"
    });

    match serde_json::from_value(logged).unwrap() {
        RunEvent::ItemRetried {
            reset_active_time, ..
        } => assert!(!reset_active_time),
        other => panic!("expected a retry, got {other:?}"),
    }
}

#[test]
fn a_retry_goes_on_from_the_step_asked_for_on_the_chosen_definition() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let run_id = harness.recorded(Some(harness.hash()), &failed_at("check"));

    assert_eq!(
        harness.retry_from(
            request(&run_id, None, Actor::User),
            RetryDefinition::Current,
            Some("implement")
        ),
        Err("The chosen definition has no step implement".into())
    );
    let retried = harness
        .retry_from(
            request(&run_id, None, Actor::User),
            RetryDefinition::Current,
            Some("fix"),
        )
        .unwrap();

    assert_eq!(
        (retried.status, retried.step.as_deref()),
        (ItemStatus::Queued, Some("fix"))
    );
    assert!(matches!(
        harness.events(&run_id).last(),
        Some(RunEvent::ItemRetried { step, .. }) if step == "fix"
    ));
}

#[test]
fn a_retry_needs_the_definition_it_asks_for() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let unrecorded = harness.recorded(None, &failed_at("check"));
    let unkept = harness.recorded(Some("abc123".into()), &failed_at("check"));

    assert_eq!(
        harness.retry(
            request(&unrecorded, None, Actor::User),
            RetryDefinition::Original
        ),
        Err(format!("Run {unrecorded} did not record its definition"))
    );
    assert_eq!(
        harness.retry(
            request(&unkept, None, Actor::User),
            RetryDefinition::Original
        ),
        Err(format!(
            "The definition run {unkept} started with was not kept"
        ))
    );
    harness.scratch.define("demo", "schema: 2\n");
    assert_eq!(
        harness.retry(
            request(&unkept, None, Actor::User),
            RetryDefinition::Current
        ),
        Err("demo has definition errors; fix them first".into())
    );
}

#[test]
fn a_retry_names_the_item_and_leaves_the_other_items_of_its_run_alone() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let empty = harness.recorded(Some(harness.hash()), &[RunEvent::Started]);
    let pair = harness.recorded(
        Some("abc123".into()),
        &[
            RunEvent::Started,
            created("a"),
            created("b"),
            moved("a", ItemStatus::Failed, Some("check")),
            moved("b", ItemStatus::Active, Some("fix")),
        ],
    );
    let retry = |run_id: &str, item: Option<&str>| {
        harness.retry(request(run_id, item, Actor::User), RetryDefinition::Current)
    };

    assert_eq!(
        retry(&empty, None),
        Err(format!("Run {empty} has no items"))
    );
    assert_eq!(
        retry(&pair, None),
        Err(format!("Run {pair} has several items; name the item"))
    );
    assert_eq!(
        retry(&pair, Some("z")),
        Err(format!("Run {pair} has no item z"))
    );
    assert_eq!(
        retry(&pair, Some("a")),
        Err(format!(
            "Other items of run {pair} are still going on its definition; retry item a on it instead"
        ))
    );
    let stopping = harness.recorded(Some(harness.hash()), &failed_at("check"));
    harness.executor.2.lock().unwrap().push(stopping.clone());
    assert_eq!(
        retry(&stopping, None),
        Err(format!("Run {stopping} is still stopping; try again"))
    );
}

#[test]
fn an_older_routine_run_is_retried_despite_newer_runs_ended_or_going_on() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let older = harness.recorded(Some(harness.hash()), &failed_at("check"));
    harness.recorded(Some(harness.hash()), &failed_at("fix"));
    harness.recorded(
        Some(harness.hash()),
        &routine_with(vec![moved("routine", ItemStatus::Active, Some("fix"))]),
    );

    let retried = harness
        .retry(request(&older, None, Actor::User), RetryDefinition::Current)
        .unwrap();

    assert_eq!(
        (retried.status, retried.step.as_deref()),
        (ItemStatus::Queued, Some("check"))
    );
    let driven = harness.driven_again();
    assert_eq!(
        (&driven[0].0.run_id, &driven[0].1),
        (&older, &vec!["routine".to_string()])
    );
}

#[test]
fn a_campaign_item_is_retried_only_in_the_newest_run_that_took_its_id() {
    let harness = Harness::new(&format!("{CAMPAIGN}{STEPS}"));
    let older = campaign_with(&harness, ["a", "b", "c"]);
    let newer = campaign_with(&harness, ["d", "e", "c"]);
    let retry = |run_id: &str| {
        harness.retry(
            request(run_id, Some("c"), Actor::User),
            RetryDefinition::Current,
        )
    };

    assert_eq!(
        retry(&older),
        Err(format!("Run {newer} has a newer item c; retry that one"))
    );
    assert!(retry(&newer).is_ok());
}

#[test]
fn kept_definitions_are_found_by_their_hash_only() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let store = harness.scratch.store();
    let unreadable = harness
        .scratch
        .0
        .join("automations/demo/definitions/abc.md");
    fs::create_dir_all(&unreadable).unwrap();

    assert!(store.kept_definition("demo", "abc").is_err());
    assert_eq!(
        store.kept_definition("demo", "../state"),
        Err("Invalid definition hash: ../state".into())
    );
    assert!(store.keep_definition("demo", "abc", "text").is_err());
}

/// A dispatched campaign run whose items `a` and `b` are active and `c` blocked on `check`.
fn campaign_full(harness: &Harness) -> String {
    campaign_with(harness, ["a", "b", "c"])
}

fn campaign_with(harness: &Harness, [a, b, c]: [&str; 3]) -> String {
    harness.recorded(
        Some(harness.hash()),
        &[
            RunEvent::Started,
            created(a),
            created(b),
            created(c),
            RunEvent::Completed {
                outcome: RunOutcome::Dispatched,
            },
            moved(a, ItemStatus::Active, Some("fix")),
            moved(b, ItemStatus::Active, Some("fix")),
            moved(c, ItemStatus::Blocked, Some("check")),
        ],
    )
}

#[test]
fn a_retried_campaign_item_waits_queued_for_a_free_slot_of_max_active() {
    let harness = Harness::new(&format!("{CAMPAIGN}{STEPS}"));
    let run_id = campaign_full(&harness);

    let retried = harness
        .retry(
            request(&run_id, Some("c"), Actor::User),
            RetryDefinition::Current,
        )
        .unwrap();

    assert_eq!(
        (retried.status, retried.cause.as_deref()),
        (ItemStatus::Queued, Some(AWAITING_SLOT))
    );
    assert!(harness.driven_again().is_empty());
    assert_eq!(harness.refill(), Refill::Idle);
    harness.start_items_due_a_slot();
    assert!(harness.driven_again().is_empty());

    harness.append(&run_id, &moved("a", ItemStatus::Completed, Some("check")));
    harness.start_items_due_a_slot();

    let driven = harness.driven_again();
    assert_eq!(driven.len(), 1);
    assert_eq!(
        (&driven[0].0.run_id, &driven[0].1),
        (&run_id, &vec!["c".to_string()])
    );
    let item = harness.item(&run_id, "c");
    assert_eq!(
        (item.status, item.cause, item.phase.as_deref()),
        (ItemStatus::Queued, None, Some("check"))
    );
    assert!(harness
        .events(&run_id)
        .contains(&RunEvent::ItemSlotTaken { item: "c".into() }));
    harness.start_items_due_a_slot();
    assert!(harness.driven_again().is_empty());
    assert_eq!(harness.refill(), Refill::Idle);
}

#[test]
fn freed_slots_go_to_the_oldest_retries_awaiting_one_before_new_items() {
    let harness = Harness::enabled(&format!("{CAMPAIGN}{STEPS}"));
    let (pass, _) = harness.executed().remove(0);
    let noop = RunEvent::Completed {
        outcome: RunOutcome::Noop,
    };
    harness.append(&pass.run_id, &noop);
    let older = campaign_full(&harness);
    let newer = campaign_with(&harness, ["d", "e", "f"]);
    for (run_id, item) in [(&older, "c"), (&newer, "f")] {
        harness
            .retry(
                request(run_id, Some(item), Actor::User),
                RetryDefinition::Current,
            )
            .unwrap();
    }
    assert!(harness.driven_again().is_empty());
    for item in ["a", "b"] {
        harness.append(&older, &moved(item, ItemStatus::Completed, Some("check")));
    }
    harness.append(&newer, &moved("d", ItemStatus::Failed, Some("check")));
    let driven_runs = || -> Vec<String> {
        let driven = harness.driven_again().into_iter();
        driven.map(|(request, _)| request.run_id).collect()
    };

    harness.start_items_due_a_slot();

    assert_eq!(driven_runs(), [older]);
    assert_eq!(harness.refill(), Refill::Idle);
    harness.append(&newer, &moved("e", ItemStatus::Failed, Some("check")));
    harness.start_items_due_a_slot();
    assert_eq!(driven_runs(), [newer]);
    assert_eq!(harness.refill(), Refill::Idle);
    assert!(harness.executed().is_empty());
}

#[test]
fn a_campaign_item_retried_with_a_free_slot_or_in_a_test_run_goes_on_at_once() {
    let harness = Harness::new(&format!("{CAMPAIGN}{STEPS}"));
    let run_id = campaign_full(&harness);
    harness.append(&run_id, &moved("b", ItemStatus::Waiting, Some("check")));

    let retried = harness
        .retry(
            request(&run_id, Some("c"), Actor::User),
            RetryDefinition::Current,
        )
        .unwrap();

    assert_eq!((retried.status, retried.cause), (ItemStatus::Queued, None));
    assert_eq!(harness.driven_again()[0].1, ["c"]);

    let test_run = harness.recorded_test(&[
        RunEvent::Started,
        created("t"),
        moved("t", ItemStatus::Blocked, Some("check")),
    ]);
    let retried = harness
        .retry(
            request(&test_run, Some("t"), Actor::User),
            RetryDefinition::Current,
        )
        .unwrap();
    assert_eq!(retried.cause, None);
    assert_eq!(harness.driven_again()[0].1, ["t"]);
}

fn taken_over(item: &str) -> RunEvent {
    RunEvent::ItemStatus {
        item: item.into(),
        status: ItemStatus::Paused,
        phase: Some("fix".into()),
        stage: None,
        cause: Some(HUMAN_TAKEOVER.into()),
        counter: None,
    }
}

#[test]
fn a_campaign_item_handed_back_waits_queued_for_a_free_slot_of_max_active() {
    let harness = Harness::new(&format!("{CAMPAIGN}{STEPS}"));
    let run_id = campaign_full(&harness);
    harness.append(&run_id, &taken_over("c"));

    let handed = harness
        .hand_back(request(&run_id, Some("c"), Actor::User), Some("Go on"))
        .unwrap();

    assert_eq!(
        (handed.status, handed.cause.as_deref()),
        (ItemStatus::Queued, Some(AWAITING_SLOT))
    );
    assert!(harness.driven_again().is_empty());
    assert!(harness.events(&run_id).contains(&RunEvent::ItemHandedBack {
        item: "c".into(),
        note: Some("Go on".into()),
        by: Actor::User,
        awaiting_slot: true,
    }));
    assert_eq!(harness.refill(), Refill::Idle);
    harness.start_items_due_a_slot();
    assert!(harness.driven_again().is_empty());

    harness.append(&run_id, &moved("a", ItemStatus::Completed, Some("check")));
    harness.start_items_due_a_slot();

    let driven = harness.driven_again();
    assert_eq!(
        (&driven[0].0.run_id, &driven[0].1),
        (&run_id, &vec!["c".to_string()])
    );
    let item = harness.item(&run_id, "c");
    assert_eq!(
        (item.status, item.cause, item.phase.as_deref()),
        (ItemStatus::Queued, None, Some("fix"))
    );
    assert!(harness
        .events(&run_id)
        .contains(&RunEvent::ItemSlotTaken { item: "c".into() }));
}

#[test]
fn freed_slots_go_to_retried_and_handed_back_items_alike_oldest_run_first() {
    let harness = Harness::new(&format!("{CAMPAIGN}{STEPS}"));
    let older = campaign_full(&harness);
    let newer = campaign_with(&harness, ["d", "e", "f"]);
    harness.append(&older, &taken_over("c"));
    harness
        .retry(
            request(&newer, Some("f"), Actor::User),
            RetryDefinition::Current,
        )
        .unwrap();
    harness
        .hand_back(request(&older, Some("c"), Actor::User), None)
        .unwrap();
    assert!(harness.driven_again().is_empty());
    for item in ["a", "b", "d", "e"] {
        let run_id = if item < "c" { &older } else { &newer };
        harness.append(run_id, &moved(item, ItemStatus::Completed, Some("check")));
    }
    let driven_runs = || -> Vec<String> {
        let driven = harness.driven_again().into_iter();
        driven.map(|(request, _)| request.run_id).collect()
    };

    harness.start_items_due_a_slot();

    assert_eq!(driven_runs(), [older, newer]);
}

#[test]
fn a_campaign_item_handed_back_with_a_free_slot_or_in_a_test_run_goes_on_at_once() {
    let harness = Harness::new(&format!("{CAMPAIGN}{STEPS}"));
    let run_id = campaign_full(&harness);
    harness.append(&run_id, &moved("b", ItemStatus::Waiting, Some("check")));
    harness.append(&run_id, &taken_over("c"));

    let handed = harness
        .hand_back(request(&run_id, Some("c"), Actor::User), None)
        .unwrap();

    assert_eq!((handed.status, handed.cause), (ItemStatus::Queued, None));
    assert_eq!(harness.driven_again()[0].1, ["c"]);

    let test_run = harness.recorded_test(&[
        RunEvent::Started,
        created("a"),
        created("b"),
        created("t"),
        moved("a", ItemStatus::Active, Some("fix")),
        moved("b", ItemStatus::Active, Some("fix")),
        taken_over("t"),
    ]);
    let handed = harness
        .hand_back(request(&test_run, Some("t"), Actor::User), None)
        .unwrap();
    assert_eq!(handed.cause, None);
    assert_eq!(harness.driven_again()[0].1, ["t"]);
}

#[test]
fn a_campaign_item_handed_back_goes_on_with_its_run_definition_though_the_file_changed_or_broke() {
    let harness = Harness::new(&format!("{CAMPAIGN}{STEPS}"));
    let original = harness.campaign();
    let text = definition::source_text(&original).unwrap();
    let store = harness.scratch.store();
    store
        .keep_definition("demo", &original.hash, &text)
        .unwrap();
    let run_id = campaign_full(&harness);
    harness.append(&run_id, &taken_over("c"));
    harness.scratch.define("demo", "schema: 2\n");

    let handed = harness
        .hand_back(request(&run_id, Some("c"), Actor::User), None)
        .unwrap();
    assert_eq!(handed.cause.as_deref(), Some(AWAITING_SLOT));

    harness
        .scratch
        .define("demo", &format!("{CAMPAIGN}\n{STEPS}"));
    assert_ne!(harness.hash(), original.hash);
    harness.append(&run_id, &moved("a", ItemStatus::Completed, Some("check")));
    harness.start_items_due_a_slot();

    let (driven, items) = harness.driven_again().remove(0);
    assert_eq!(items, ["c"]);
    assert_eq!(driven.definition_hash, original.hash);
    let run = store.run("demo", &run_id).unwrap();
    assert!(run.goes_on_with_kept_definition());
}

#[test]
fn a_taken_over_item_is_not_handed_back_to_a_definition_without_its_step() {
    let harness = Harness::new(&format!("{CAMPAIGN}{STEPS}"));
    let run_id = campaign_full(&harness);
    harness.append(&run_id, &moved("a", ItemStatus::Completed, Some("check")));
    harness.append(&run_id, &moved("b", ItemStatus::Failed, Some("check")));
    harness.append(&run_id, &taken_over("c"));
    let renamed = STEPS.replace("id: fix", "id: repair");
    harness
        .scratch
        .define("demo", &format!("{CAMPAIGN}{renamed}"));
    harness
        .retry(
            request(&run_id, Some("b"), Actor::User),
            RetryDefinition::Current,
        )
        .unwrap();

    assert_eq!(
        harness.hand_back(request(&run_id, Some("c"), Actor::User), None),
        Err(
            "The definition its run goes on with has no step fix; retry item c from another step \
             with `wtm automation retry --from <step>` instead"
                .into()
        )
    );
    let retried = harness.retry_from(
        request(&run_id, Some("c"), Actor::User),
        RetryDefinition::Current,
        Some("repair"),
    );
    assert_eq!(retried.unwrap().step.as_deref(), Some("repair"));
}

#[test]
fn a_taken_over_item_whose_run_has_others_going_on_is_pointed_to_its_hand_back() {
    let harness = Harness::new(&format!("{CAMPAIGN}{STEPS}"));
    let run_id = campaign_full(&harness);
    harness.append(&run_id, &taken_over("c"));
    harness
        .scratch
        .define("demo", &format!("{CAMPAIGN}\n{STEPS}"));

    assert_eq!(
        harness.retry(
            request(&run_id, Some("c"), Actor::User),
            RetryDefinition::Current
        ),
        Err(format!(
            "Other items of run {run_id} are still going on its definition; hand item c back instead"
        ))
    );
}

#[test]
fn a_hand_back_needs_a_run_that_recorded_its_definition() {
    let harness = Harness::new(&format!("{TARGET}{STEPS}"));
    let run_id = harness.recorded(None, &routine_with(vec![taken_over("routine")]));

    assert_eq!(
        harness.hand_back(request(&run_id, None, Actor::User), None),
        Err(format!("Run {run_id} did not record its definition"))
    );
}

#[test]
fn a_hand_back_logged_before_slots_counted_reads_as_going_on_at_once() {
    let logged = json!({ "type": "item_handed_back", "item": "c", "by": "user" });

    match serde_json::from_value(logged).unwrap() {
        RunEvent::ItemHandedBack { awaiting_slot, .. } => assert!(!awaiting_slot),
        other => panic!("expected a hand back, got {other:?}"),
    }
}
