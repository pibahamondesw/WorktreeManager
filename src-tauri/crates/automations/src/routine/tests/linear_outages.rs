use std::sync::atomic::AtomicUsize;

use super::select::found_nothing;
use super::waits::settles;
use super::*;
use crate::actions::linear::{Issue, LinearSearch};
use crate::outages::{linear, service_block, Refusal};
use crate::selector::sources::ItemSources;
use wtm_base::service::{Service, ServiceError};

const SHIP: &str = "authorization: { allow: [linear_write, task_log] }
tracker: { linear: { team: ENG } }
steps:
  - id: ship
    publish:
      - wtm.task_log: { entry: Shipping }
      - linear.state: { state: Done }
      - wtm.task_log: { entry: Shipped }
";
const FROM_LINEAR: &str = "steps:
  - id: take
    select: { linear: { filter: { state: { name: { eq: Todo } } } } }
  - id: work
    agent: {}
";

/// Linear, both as the app's operations and as the engine's own queries reach it.
#[derive(Default)]
struct Linear {
    out: AtomicBool,
    moved: AtomicUsize,
}

impl Linear {
    fn is_out() -> Arc<Self> {
        let linear = Self::default();
        linear.recover(false);
        Arc::new(linear)
    }

    fn recover(&self, back: bool) {
        self.out.store(!back, Ordering::SeqCst);
    }
}

impl OperationsBridge for Linear {
    fn call(&self, method: &str, params: Value) -> Value {
        if method != "linear.issue-state" {
            return LoggingBridge.call(method, params);
        }
        if self.out.load(Ordering::SeqCst) {
            return json!({ "ok": false, "error": {
                "code": "linear_failed",
                "message": "Linear could not be reached",
                "details": { "service": "linear", "failure": "transient" },
            } });
        }
        self.moved.fetch_add(1, Ordering::SeqCst);
        LoggingBridge.call(method, params)
    }
}

impl LinearSearch for Linear {
    fn issues_matching(
        &self,
        workspace_id: &str,
        _: &serde_json::Map<String, Value>,
        _: u64,
    ) -> Result<Vec<Issue>, ServiceError> {
        assert_eq!(workspace_id, "w1");
        if self.out.load(Ordering::SeqCst) {
            let message = "Linear answered 503".into();
            return Err(ServiceError::unreachable(Service::Linear, message));
        }
        Ok(Vec::new())
    }
}

fn executor(harness: &Harness, linear: &Arc<Linear>) -> RoutineExecutor {
    let mut executor = harness.restarted().with_item_sources(ItemSources {
        linear: linear.clone(),
        ..ItemSources::default()
    });
    executor.bridge = linear.clone();
    executor
}

fn routine(steps: &str, linear: &Arc<Linear>) -> Harness {
    let mut harness = Harness::routine(steps, FakeSessions::default());
    harness.executor = executor(&harness, linear);
    harness.save(enabled_with_failures(2));
    harness
}

fn waits(harness: &Harness, run_id: &str) {
    let run = harness.state(run_id);
    assert_eq!(run.status, RunStatus::Running);
    let [attempt] = run.items[0].steps.as_slice() else {
        panic!("expected one attempt: {:?}", run.items[0].steps);
    };
    assert_eq!((attempt.attempt, attempt.status), (1, StepStatus::Waiting));
    let cause = attempt.cause.as_deref();
    assert_eq!(cause, Some("linear_unreachable: Linear answered 503"));
    assert_eq!(effects(&run, "ship"), [EffectStatus::Executed]);
    assert_eq!(harness.automation().consecutive_failures, 2);
}

#[test]
fn a_publish_step_waits_for_linear_and_goes_on_from_the_effect_it_refused() {
    let service = Linear::is_out();
    let harness = routine(SHIP, &service);

    let run = harness.run();

    waits(&harness, &run.id);
    harness.check_agent(&harness.executor);
    waits(&harness, &run.id);
    let outage = harness.scratch.store().outage(&linear("w1")).unwrap();
    assert_eq!(
        (outage.checks, outage.automations),
        (1, vec!["demo".into()])
    );

    service.recover(true);
    harness.executor.wake_waiting();
    waits(&harness, &run.id);

    harness.check_agent(&harness.executor);
    settles(&harness, &run.id, RunStatus::Completed);
    let ended = harness.state(&run.id);
    assert_eq!(ended.items[0].steps.len(), 1);
    assert_eq!(effects(&ended, "ship"), [EffectStatus::Executed; 3]);
    assert_eq!(service.moved.load(Ordering::SeqCst), 1);
    assert_eq!(harness.scratch.store().outage(&linear("w1")), None);
}

#[test]
fn a_publish_step_waiting_for_linear_goes_on_after_a_restart() {
    let service = Linear::is_out();
    let harness = routine(SHIP, &service);
    let run = harness.run();

    let restarted = harness.rearm(executor(&harness, &service), &run.id);
    waits(&harness, &run.id);

    service.recover(true);
    harness.check_agent(&restarted);
    settles(&harness, &run.id, RunStatus::Completed);
    assert_eq!(service.moved.load(Ordering::SeqCst), 1);
}

#[test]
fn a_publish_step_does_not_wait_for_the_linear_of_another_workspace() {
    let service = Linear::is_out();
    let harness = routine(SHIP, &service);
    let run = harness.run();
    let store = harness.scratch.store();
    let error = ServiceError::unreachable(Service::Linear, "Linear answered 503".into());
    let refusal = Refusal {
        agent: &linear("w2"),
        block: &service_block(&error).unwrap(),
        automation: "demo",
        run_id: &run.id,
    };
    store
        .report_outage(&refusal, crate::routine::waits::now_ms())
        .unwrap();

    service.recover(true);
    harness.check_agent(&harness.executor);

    settles(&harness, &run.id, RunStatus::Completed);
    assert!(store.outage(&linear("w2")).is_some());
}

#[test]
fn a_run_takes_nothing_from_a_linear_queue_out_of_reach() {
    let harness = routine(FROM_LINEAR, &Linear::is_out());

    let run = harness.run();

    assert_eq!(found_nothing(&run), Some("Linear answered 503"));
    assert_eq!(harness.automation().consecutive_failures, 2);
}
