//! A campaign migrated to a routine with items in progress, and gone back to.

use super::campaign::{by_branch, item, wait_until};
use super::*;
use crate::actions::intervene::RetryDefinition;
use crate::definition::migrate::{self, Applied};
use wtm_base::test_support::write_executable;

const ITEMS: &str = r#"{"items":[{"id":"a","version":"1"},{"id":"b","version":"1"}]}"#;
const WAITS: &str = "target: { workspace: Acme, repos: [rails], task: none }\nagent: { id: claude }\nselector: { run: [scripts/select.sh] }\npools: { active: 1 }\nsteps:\n  - id: go\n    wait: { signal: deploy }\n  - id: work\n    command: [/usr/bin/true]\n";

impl Harness {
    fn waiting_campaign() -> (Self, RunState) {
        let harness = Self::new(WAITS, by_branch(None), FakeSessions::default());
        harness.selector_printing(r#"{"items":[{"id":"a","version":"1"}]}"#);
        let run = harness.run();
        assert_eq!(item(&run, "a").status, ItemStatus::Waiting);
        harness.selector_printing(ITEMS);
        harness.save(enabled_with_failures(0));
        (harness, run)
    }

    fn migrate(&self) {
        let applied = migrate::apply(
            &self.scratch.store(),
            &self.automations_root(),
            "demo",
            &environment(),
            None,
        );
        assert!(matches!(applied, Ok(Applied::Applied { .. })));
    }

    fn go_back(&self) -> Applied {
        let store = self.scratch.store();
        migrate::undo(&store, &self.automations_root(), "demo", &environment()).unwrap()
    }

    fn automations_root(&self) -> PathBuf {
        self.scratch.0.join("automations")
    }

    fn quiet(&self) {
        wait_until(|| self.executor.in_flight.lock().unwrap().is_empty());
    }

    fn go(&self, run_id: &str) {
        self.quiet();
        self.signal(run_id, "go", None, json!({})).unwrap();
        self.executor.wake_ready();
    }

    fn taken(&self) -> Vec<(String, Option<String>)> {
        let store = self.scratch.store();
        let mut ids = store.run_ids("demo").unwrap();
        ids.sort_unstable();
        ids.into_iter()
            .map(|id| {
                let run = store.run("demo", &id).unwrap();
                let defined = run.items.first().and_then(|item| item.defined.clone());
                (id, defined.map(|defined| defined.id))
            })
            .filter(|(_, defined)| defined.is_some())
            .collect()
    }
}

#[test]
fn the_items_in_progress_go_on_and_none_is_taken_again() {
    let (harness, before) = Harness::waiting_campaign();

    harness.migrate();
    assert_eq!(harness.scratch.store().run_ids("demo").unwrap().len(), 1);
    harness.executor.wake_ready();
    wait_until(|| harness.state(&before.id).pinned_hash() == Some(harness.hash().as_str()));
    harness.go(&before.id);

    wait_until(|| item(&harness.state(&before.id), "a").status == ItemStatus::Completed);
    wait_until(|| !harness.taken().is_empty());
    harness.quiet();
    let taken = harness.taken();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].1.as_deref(), Some("b"));
}

#[test]
fn the_campaign_it_goes_back_to_does_not_take_what_the_routine_did() {
    let (harness, _) = Harness::waiting_campaign();
    harness.migrate();
    harness.run();
    harness.quiet();
    assert!(matches!(harness.go_back(), Applied::Blocked { .. }));
    let (run_id, taken) = harness.taken().remove(0);
    assert_eq!(taken.as_deref(), Some("b"));
    harness.executor.wake_ready();
    harness.go(&run_id);
    wait_until(|| harness.state(&run_id).status == RunStatus::Completed);
    harness.quiet();

    assert!(matches!(harness.go_back(), Applied::Applied { .. }));

    let pass = harness.run();
    assert_eq!(pass.outcome, Some(RunOutcome::Noop));
    assert!(pass.items.is_empty());
}

#[test]
fn an_item_taken_over_before_migrating_is_handed_back_to_the_campaign_it_was() {
    let blocked = TurnEnd::Ended {
        code: Some(1),
        message: None,
    };
    let steps = "steps:\n  - id: fix\n    agent: {}\n    on_fail: block\n";
    let sessions = FakeSessions::ending([blocked]);
    let harness = Harness::campaign(steps, by_branch(None), sessions);
    harness.selector_printing(r#"{"items":[{"id":"a","version":"1"}]}"#);
    let before = harness.run();
    assert_eq!(item(&before, "a").status, ItemStatus::Blocked);
    harness.take_over(&before.id, Duration::ZERO).unwrap();

    harness.migrate();
    harness.hand_back(&before.id, None).unwrap();

    wait_until(|| item(&harness.state(&before.id), "a").status == ItemStatus::Completed);
    assert!(harness.taken().is_empty());
}

#[test]
fn a_campaign_item_is_not_retried_once_the_routine_took_it() {
    let ready = WAITS.replace(
        "steps:\n",
        "steps:\n  - id: ready\n    command: [scripts/ready.sh]\n",
    );
    let harness = Harness::new(&ready, by_branch(None), FakeSessions::default());
    let script = harness.folder().join("scripts/ready.sh");
    harness.selector_printing(r#"{"items":[{"id":"a","version":"1"}]}"#);
    write_executable(&script, "#!/bin/sh\nexit 1\n");
    let before = harness.run();
    assert_eq!(item(&before, "a").status, ItemStatus::Failed);
    write_executable(&script, "#!/bin/sh\nexit 0\n");
    harness.migrate();
    let holding = harness.run();
    assert_eq!(holding.items[0].status, ItemStatus::Waiting);

    let refused = harness.retry(&before.id, RetryDefinition::Original);

    let reason = format!("Run {} took item a since; go on with that one", holding.id);
    assert_eq!(refused, Err(reason));
}
