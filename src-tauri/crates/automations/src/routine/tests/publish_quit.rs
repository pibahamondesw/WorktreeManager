use super::campaign::wait_until;
use super::*;

const HAND_OVER: &str = "authorization: { allow: [chat_open, task_log], caps: { chat_open: 1 } }
steps:
  - id: hand
    publish:
      - wtm.chat_open: { agent: claude, message: Review }
      - wtm.task_log: { entry: Handed over }
";
const HAND_OVER_AGAIN: &str = "  - id: again
    publish:
      - wtm.chat_open: { agent: claude, message: Review again }
";

/// Answers every call, holding the first one to `held` until the test lets it end.
struct HeldBridge {
    held: &'static str,
    answer: Mutex<Option<mpsc::Receiver<Value>>>,
    calls: Mutex<Vec<String>>,
}

impl HeldBridge {
    fn holding(held: &'static str) -> (mpsc::Sender<Value>, Arc<Self>) {
        let (sender, answer) = mpsc::channel();
        let bridge = Self {
            held,
            answer: Mutex::new(Some(answer)),
            calls: Mutex::default(),
        };
        (sender, Arc::new(bridge))
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl OperationsBridge for HeldBridge {
    fn call(&self, method: &str, _params: Value) -> Value {
        self.calls.lock().unwrap().push(method.to_string());
        if method == self.held {
            let answer = self.answer.lock().unwrap().take();
            if let Some(answer) = answer {
                return answer.recv().unwrap();
            }
        }
        answered(method)
    }
}

fn answered(method: &str) -> Value {
    let data = match method {
        "task.chat" => json!({ "conversationId": "c-1", "continued": false }),
        "workspace.list" => json!([{ "id": "w1", "name": "Acme", "repos": [
            { "id": "r1", "name": "rails", "localPath": "/repos/rails" },
        ] }]),
        "task.list" => json!([]),
        "task.create" => json!({
            "id": "t-review",
            "branchName": "feature/review",
            "members": [{ "repoId": "r1", "path": "/wt/review" }],
        }),
        _ => json!({ "status": "appended", "path": "log.md" }),
    };
    json!({ "ok": true, "data": data })
}

fn app_closed() -> Value {
    json!({ "ok": false, "error": { "message": "The app is closing" } })
}

fn executor_with_bridge(harness: &Harness, bridge: &Arc<HeldBridge>) -> RoutineExecutor {
    RoutineExecutor::new(
        harness.scratch.store(),
        Arc::new(DirectoryDefinitions(harness.scratch.0.join("automations"))),
        harness.tasks.clone(),
        harness.sessions.clone(),
        Arc::new(CliForge::default()),
        bridge.clone(),
    )
}

struct HeldRun {
    harness: Harness,
    bridge: Arc<HeldBridge>,
    request: RunRequest,
    answer: mpsc::Sender<Value>,
}

impl HeldRun {
    /// Starts a routine and stops it in its first call to `held`.
    fn at(steps: &str, held: &'static str) -> Self {
        let (answer, bridge) = HeldBridge::holding(held);
        let mut harness = Harness::routine(steps, FakeSessions::default());
        harness.executor = executor_with_bridge(&harness, &bridge);
        let request = harness.claim(false, now());
        harness.executor.execute(request.clone(), None);
        wait_until(|| bridge.calls().iter().any(|method| method == held));
        Self {
            harness,
            bridge,
            request,
            answer,
        }
    }

    fn end_call(&self, answer: Value) {
        self.answer.send(answer).unwrap();
        wait_until(|| !self.harness.executor.owns(&self.request.run_id));
    }

    /// Quits the app during the call, which then gets `answer`.
    fn quit(&self, answer: Value) -> RunState {
        self.harness.executor.quit();
        self.end_call(answer);
        self.harness.state_of(&self.request)
    }

    fn restart(&self) -> RunState {
        let restarted = executor_with_bridge(&self.harness, &self.bridge);
        self.harness.restart_as(restarted, &self.request);
        self.harness.state_of(&self.request)
    }
}

#[test]
fn a_chat_opened_before_the_app_quit_is_not_opened_again() {
    let held = HeldRun::at(HAND_OVER, "task.log-append");

    let run = held.quit(app_closed());

    assert_eq!(run.status, RunStatus::Interrupted);
    assert_eq!(effects(&run, "hand"), [EffectStatus::Executed]);

    let run = held.restart();

    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.items[0].steps[0].attempt, 1);
    assert_eq!(effects(&run, "hand"), [EffectStatus::Executed; 2]);
    assert_eq!(
        held.bridge.calls(),
        ["task.chat", "task.log-append", "task.log-append"]
    );
}

#[test]
fn an_effect_that_ends_after_the_app_quit_is_recorded_and_the_next_waits_for_the_restart() {
    let held = HeldRun::at(HAND_OVER, "task.chat");

    let run = held.quit(answered("task.chat"));

    assert_eq!(effects(&run, "hand"), [EffectStatus::Executed]);
    assert_eq!(held.bridge.calls(), ["task.chat"]);

    let run = held.restart();

    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(held.bridge.calls(), ["task.chat", "task.log-append"]);
}

#[test]
fn an_effect_done_before_the_app_quit_counts_toward_its_cap() {
    let steps = format!("{HAND_OVER}{HAND_OVER_AGAIN}");
    let held = HeldRun::at(&steps, "task.log-append");
    held.quit(app_closed());

    let run = held.restart();

    assert_eq!(run.items[0].status, ItemStatus::Blocked);
    assert_eq!(run.items[0].cause.as_deref(), Some("cap:chat_open"));
    assert_eq!(effects(&run, "again"), [EffectStatus::Capped]);
    let calls = held.bridge.calls();
    let opened = calls.iter().filter(|method| *method == "task.chat");
    assert_eq!(opened.count(), 1);
}

#[test]
fn an_item_goes_on_in_the_task_it_created_before_the_app_quit() {
    let steps = "authorization: { allow: [task_create, task_log] }
steps:
  - id: open
    publish:
      - wtm.task_create: { branch: feature/review }
      - wtm.task_log: { entry: Opened }
  - id: review
    agent: {}
";
    let held = HeldRun::at(steps, "task.log-append");

    let run = held.quit(app_closed());

    assert_eq!(run.task_id.as_deref(), Some("t-review"));

    let run = held.restart();

    assert_eq!(run.status, RunStatus::Completed);
    let calls = held.bridge.calls();
    let created = calls.iter().filter(|method| *method == "task.create");
    assert_eq!(created.count(), 1);
    let places = held.harness.sessions.places.lock().unwrap();
    assert_eq!(places[0].id, "t-review");
}

#[test]
fn no_effect_runs_after_one_the_run_log_did_not_take() {
    let held = HeldRun::at(HAND_OVER, "task.chat");
    let store = held.harness.scratch.store();
    let run_dir = store.run_dir("demo", &held.request.run_id).unwrap();
    let log = run_dir.join("events.jsonl");
    fs::remove_file(&log).unwrap();
    fs::create_dir(&log).unwrap();

    held.end_call(answered("task.chat"));

    assert_eq!(held.bridge.calls(), ["task.chat"]);
}
