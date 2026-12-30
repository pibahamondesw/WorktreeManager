//! What a routine's `select` step claims, against what other runs hold.

use super::*;
use crate::selector::claim::{self, Claim as Claimed, Claimant};

fn routine_run(store: &RunStore, test: bool) -> String {
    let run_id = claim(store, test);
    let created = RunEvent::ItemCreated {
        item: ROUTINE_ITEM.into(),
        version: "definition".into(),
        title: None,
        data: Map::new(),
    };
    store
        .writer(NAME)
        .unwrap()
        .append(&run_id, &created)
        .unwrap();
    set_item_status(store, &run_id, ROUTINE_ITEM, ItemStatus::Active);
    run_id
}

fn claim_in(
    store: &RunStore,
    run_id: &str,
    policy: &SelectionPolicy,
    selector: &dyn Selector,
    pull_requests: &dyn OpenPullRequests,
) -> Result<Claimed, String> {
    let test = is_test_run(&store.run(NAME, run_id).unwrap());
    let claimant = Claimant {
        step: "select",
        attempt: 1,
        test,
    };
    claim::claim(
        &pass(store, run_id, policy),
        &claimant,
        selector,
        pull_requests,
    )
}

fn claimed_id(claimed: Result<Claimed, String>) -> String {
    match claimed.unwrap() {
        Claimed::Item(item) => format!("{}@{}", item.id, item.version),
        Claimed::Nothing(why) => why,
    }
}

fn take(store: &RunStore, policy: &SelectionPolicy, selector: &dyn Selector) -> (String, String) {
    let run_id = routine_run(store, false);
    let claimed = claim_in(store, &run_id, policy, selector, &no_busy_files());
    (run_id, claimed_id(claimed))
}

fn queue(ids: &[&str]) -> FakeSelector {
    FakeSelector::items(ids.iter().map(|id| candidate(id, "1")).collect())
}

fn end(store: &RunStore, run_id: &str, status: ItemStatus) {
    set_item_status(store, run_id, ROUTINE_ITEM, status);
    let event = match status {
        ItemStatus::Failed => RunEvent::Failed {
            reason: FailureReason::StepFailed,
        },
        _ => RunEvent::Completed {
            outcome: RunOutcome::Reported,
        },
    };
    store.writer(NAME).unwrap().append(run_id, &event).unwrap();
}

/// Lets another run take its item while this one reads the queue.
struct Overtaken<'a> {
    store: &'a RunStore,
    other: String,
    queue: FakeSelector,
    policy: SelectionPolicy,
    taken: RefCell<Option<String>>,
}

impl Selector for Overtaken<'_> {
    fn select(&self, input: &SelectorInput) -> Result<SelectorOutput, ServiceError> {
        let other = claim_in(
            self.store,
            &self.other,
            &self.policy,
            &self.queue,
            &no_busy_files(),
        );
        *self.taken.borrow_mut() = Some(claimed_id(other));
        self.queue.select(input)
    }
}

fn overtaken(store: &RunStore, active_pool: u64) -> (String, String) {
    let policy = || SelectionPolicy {
        active_pool,
        ..policy()
    };
    let selector = Overtaken {
        store,
        other: routine_run(store, false),
        queue: queue(&["a", "b"]),
        policy: policy(),
        taken: RefCell::default(),
    };
    let (_, taken) = take(store, &policy(), &selector);
    (selector.taken.take().unwrap(), taken)
}

#[test]
fn a_run_takes_the_first_new_item_and_records_it_as_its_own() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let selector = queue(&["a", "b"]);

    let (first, taken) = take(&store, &policy(), &selector);

    assert_eq!(taken, "a@1");
    assert_eq!(selector.input().free, 1);
    let defined = store.run(NAME, &first).unwrap().items[0].defined.clone();
    assert_eq!(defined.unwrap().id, "a");
    end(&store, &first, ItemStatus::Completed);
    assert_eq!(take(&store, &policy(), &selector).1, "b@1");
    let active = selector.input().active;
    assert!(active.is_empty(), "{active:?}");
}

#[test]
fn runs_that_read_the_queue_at_once_take_different_items() {
    let scratch = Scratch::new();

    let taken = overtaken(&scratch.store(), 5);

    assert_eq!(taken, ("a@1".into(), "b@1".into()));
}

#[test]
fn runs_that_read_the_queue_at_once_do_not_exceed_the_active_pool() {
    let scratch = Scratch::new();

    let taken = overtaken(&scratch.store(), 1);

    assert_eq!(taken, ("a@1".into(), "pools.active is full".into()));
}

#[test]
fn a_run_that_ended_while_it_read_the_queue_takes_nothing() {
    struct Ends<'a>(&'a RunStore, String);
    impl Selector for Ends<'_> {
        fn select(&self, input: &SelectorInput) -> Result<SelectorOutput, ServiceError> {
            end(self.0, &self.1, ItemStatus::Canceled);
            queue(&["a"]).select(input)
        }
    }
    let scratch = Scratch::new();
    let store = scratch.store();
    let run_id = routine_run(&store, false);
    let selector = Ends(&store, run_id.clone());

    let claimed = claim_in(&store, &run_id, &policy(), &selector, &no_busy_files());

    assert_eq!(claimed_id(claimed), "the run ended");
}

#[test]
fn waiting_items_free_their_slot_and_keep_their_exclusive_values() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let policy = SelectionPolicy {
        active_pool: 1,
        exclusive_on: vec!["files".into()],
        ..policy()
    };
    let on = |id: &str, file: &str| with_data(id, json!({ "files": [file] }));
    let selector = FakeSelector::items(vec![on("a", "x"), on("b", "x"), on("c", "y")]);
    let (first, _) = take(&store, &policy, &selector);
    assert_eq!(take(&store, &policy, &selector).1, "pools.active is full");

    set_item_status(&store, &first, ROUTINE_ITEM, ItemStatus::Waiting);

    assert_eq!(take(&store, &policy, &selector).1, "c@1");
    assert_eq!(selector.input().active[0].id, "a");
}

#[test]
fn the_items_a_campaign_left_are_neither_taken_again_nor_exceeded() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let policy = SelectionPolicy {
        active_pool: 1,
        ..policy()
    };
    let campaign = run_pass(&store, &policy, &queue(&["a"]));
    let selector = queue(&["a", "b"]);
    assert_eq!(take(&store, &policy, &selector).1, "pools.active is full");

    set_item_status(&store, &campaign, "a", ItemStatus::Completed);

    assert_eq!(take(&store, &policy, &selector).1, "b@1");
}

#[test]
fn a_campaign_does_not_take_again_what_a_routine_worked_on() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let (done, _) = take(&store, &policy(), &queue(&["a"]));
    end(&store, &done, ItemStatus::Completed);

    let campaign = run_pass(&store, &policy(), &queue(&["a", "b"]));

    assert_eq!(item_ids(&store, &campaign), ["b@1"]);
}

#[test]
fn a_failed_run_releases_its_item() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let (failed, _) = take(&store, &policy(), &queue(&["a"]));
    end(&store, &failed, ItemStatus::Failed);

    assert_eq!(take(&store, &policy(), &queue(&["a"])).1, "a@1");
}

#[test]
fn a_step_that_chooses_again_and_finds_nothing_releases_its_item() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let (run_id, _) = take(&store, &policy(), &queue(&["a"]));
    let found_nothing = RunEvent::StepStatus {
        item: ROUTINE_ITEM.into(),
        step: "select".into(),
        attempt: 2,
        status: crate::store::events::StepStatus::Succeeded,
        process_end: None,
        exit_code: None,
        outcome: Some(crate::store::events::StepOutcome::Noop),
        stage: None,
        verdict: None,
        cause: None,
        head: None,
    };
    let writer = store.writer(NAME).unwrap();
    writer.append(&run_id, &found_nothing).unwrap();
    drop(writer);

    assert_eq!(store.run(NAME, &run_id).unwrap().items[0].defined, None);
    assert_eq!(take(&store, &policy(), &queue(&["a"])).1, "a@1");
}

#[test]
fn open_pull_requests_bound_the_items_taken() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let policy = SelectionPolicy {
        open_prs: 1,
        ..policy()
    };
    let run_id = routine_run(&store, false);
    let open = FakePullRequests::answering(Ok(vec![open_pr("https://github.com/o/r/pull/1", &[])]));

    let claimed = claim_in(&store, &run_id, &policy, &queue(&["a"]), &open);

    assert_eq!(claimed_id(claimed), "pools.open_prs is full");
}

#[test]
fn github_failures_that_may_pass_take_nothing_and_the_others_fail() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let run_id = routine_run(&store, false);
    let answer = |error: ServiceError| {
        let failing = FakePullRequests::answering(Err(error));
        claim_in(&store, &run_id, &policy(), &queue(&["a"]), &failing)
    };

    let passing = answer(ServiceError::unreachable(
        Service::Github,
        "rate limited".into(),
    ));
    let lasting = answer("no such repository".to_string().into());

    assert_eq!(passing, Ok(Claimed::Nothing("rate limited".into())));
    assert_eq!(lasting, Err("no such repository".into()));
}

#[test]
fn a_queue_out_of_reach_takes_nothing_and_one_that_fails_otherwise_fails() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let run_id = routine_run(&store, false);
    let read = |queue: FakeSelector| claim_in(&store, &run_id, &policy(), &queue, &no_busy_files());

    let passing = read(FakeSelector::unreachable("Linear answered 503"));
    let lasting = read(FakeSelector::failing("exit 1"));

    assert_eq!(passing, Ok(Claimed::Nothing("Linear answered 503".into())));
    assert_eq!(lasting, Err("exit 1".into()));
}

#[test]
fn a_run_without_items_says_why() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let (first, _) = take(&store, &policy(), &queue(&["a"]));
    end(&store, &first, ItemStatus::Completed);
    take(&store, &policy(), &queue(&["b"]));
    let nothing = |reason: Option<&str>| {
        FakeSelector::returning(SelectorOutput::Nothing {
            reason: reason.map(String::from),
        })
    };
    let why = |selector: FakeSelector| take(&store, &policy(), &selector).1;

    assert_eq!(
        why(queue(&["a", "b"])),
        "the 2 items in the queue are done or in progress"
    );
    assert_eq!(
        why(queue(&["a"])),
        "the only item in the queue is done or in progress"
    );
    assert_eq!(why(nothing(None)), "the queue is empty");
    assert_eq!(why(nothing(Some("off hours"))), "off hours");
    assert_eq!(
        why(FakeSelector::returning(SelectorOutput::AgentOut(
            SkipReason::UsageLimit
        ))),
        "no agent to work: usage_limit"
    );
    let run_id = routine_run(&store, false);
    let failing = FakeSelector::failing("boom");
    let failed = claim_in(&store, &run_id, &policy(), &failing, &no_busy_files());
    assert_eq!(failed, Err("boom".into()));
}

fn moving_cursor(ids: &[&str], cursor: i64) -> FakeSelector {
    FakeSelector::returning(SelectorOutput::Items {
        items: ids.iter().map(|id| candidate(id, "1")).collect(),
        cursor: Some(json!(cursor)),
    })
}

#[test]
fn the_cursor_moves_with_the_item_and_never_back() {
    struct MovesFirst<'a>(&'a RunStore, FakeSelector);
    impl Selector for MovesFirst<'_> {
        fn select(&self, input: &SelectorInput) -> Result<SelectorOutput, ServiceError> {
            let state = AutomationState {
                cursor: Some(json!(9)),
                ..self.0.state(NAME).unwrap()
            };
            self.0.writer(NAME).unwrap().save_state(&state).unwrap();
            self.1.select(input)
        }
    }
    let scratch = Scratch::new();
    let store = scratch.store();
    let cursor = || store.state(NAME).unwrap().cursor;
    take(&store, &policy(), &moving_cursor(&["a"], 1));
    assert_eq!(cursor(), Some(json!(1)));

    let late = MovesFirst(&store, moving_cursor(&["b"], 2));
    take(&store, &policy(), &late);

    assert_eq!(late.1.input().cursor, Some(json!(1)));
    assert_eq!(cursor(), Some(json!(9)));
}

fn enabled(store: &RunStore) {
    let state = AutomationState {
        enabled: true,
        pause_reason: None,
        ..AutomationState::default()
    };
    store.writer(NAME).unwrap().save_state(&state).unwrap();
}

#[test]
fn an_empty_queue_completes_the_routine_once_no_item_is_left() {
    let scratch = Scratch::new();
    let store = scratch.store();
    enabled(&store);
    let policy = SelectionPolicy {
        complete_when_empty: true,
        ..policy()
    };
    let (last, _) = take(&store, &policy, &queue(&["a"]));
    set_item_status(&store, &last, ROUTINE_ITEM, ItemStatus::Waiting);
    take(&store, &policy, &queue(&["a"]));
    assert!(store.state(NAME).unwrap().enabled);
    end(&store, &last, ItemStatus::Completed);

    take(&store, &policy, &queue(&["a"]));

    let state = store.state(NAME).unwrap();
    assert!(!state.enabled);
    assert_eq!(state.pause_reason, Some(PauseReason::Completed));
}

#[test]
fn a_test_run_takes_an_item_without_leaving_a_trace() {
    let scratch = Scratch::new();
    let store = scratch.store();
    enabled(&store);
    let policy = SelectionPolicy {
        complete_when_empty: true,
        ..policy()
    };
    let run_id = routine_run(&store, true);
    let selector = moving_cursor(&["a"], 1);

    let claimed = claim_in(&store, &run_id, &policy, &selector, &no_busy_files());

    assert_eq!(claimed_id(claimed), "a@1");
    assert_eq!(store.state(NAME).unwrap().cursor, None);
    assert_eq!(take(&store, &policy, &queue(&["a"])).1, "a@1");
}

#[test]
fn the_cursor_waits_for_the_items_left_for_the_next_runs() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let cursor = || store.state(NAME).unwrap().cursor;
    let page = moving_cursor(&["a", "b"], 1);

    assert_eq!(take(&store, &policy(), &page).1, "a@1");
    assert_eq!(cursor(), None);

    assert_eq!(take(&store, &policy(), &page).1, "b@1");
    assert_eq!(cursor(), Some(json!(1)));
}
