use super::waits::settles;
use super::*;
use wtm_base::test_support::write_executable;

const TRIAGED: &str = r#"{"verdict":"pass","summary":"feature/review","findings":[]}"#;

/// Lists the workspace and `listed` tasks, and creates tasks in `worktree`.
struct TaskBridge(PathBuf, Value);

impl OperationsBridge for TaskBridge {
    fn call(&self, method: &str, params: Value) -> Value {
        let data = match method {
            "workspace.list" => json!([{ "id": "w1", "name": "Acme", "repos": [
                { "id": "r1", "name": "rails", "localPath": "/repos/rails" },
            ] }]),
            "task.list" => self.1.clone(),
            "task.create" => json!({
                "id": "t-review",
                "branchName": params["input"]["branchName"],
                "members": [{ "repoId": "r1", "path": self.0 }],
            }),
            _ => panic!("unexpected call to {method}"),
        };
        json!({ "ok": true, "data": data, "warnings": [] })
    }
}

fn harness(steps: &str, worktree: &Scratch, bridge: TaskBridge) -> Harness {
    let mut harness = Harness::new(
        &format!("{TARGET}{steps}"),
        FakeTasks {
            worktree: Some(worktree.0.clone()),
            ..FakeTasks::default()
        },
        FakeSessions::ending([replied(TRIAGED)]),
    );
    harness.executor = RoutineExecutor::new(
        harness.scratch.store(),
        Arc::new(DirectoryDefinitions(harness.scratch.0.join("automations"))),
        harness.tasks.clone(),
        harness.sessions.clone(),
        Arc::new(CliForge::default()),
        Arc::new(bridge),
    );
    harness
}

#[test]
fn the_steps_after_task_create_work_in_the_task_it_resolved() {
    let first = Scratch::new();
    let created = Scratch::new();
    let steps = r#"authorization: { allow: [task_create] }
steps:
  - id: triage
    agent: { result: verdict }
  - id: open
    publish:
      - wtm.task_create: { branch: "{steps.triage.result.summary}" }
  - id: check
    command: [/bin/sh, -c, 'printf "%s %s %s" "$WTM_TASK_ID" "$1" "$(cat "$WTM_STEP_OUTPUTS")" > out.txt', sh, "{task.branch}"]
  - id: review
    agent: {}
"#;
    let harness = harness(steps, &first, TaskBridge(created.0.clone(), json!([])));

    let run = harness.run();

    assert_eq!(run.task_id.as_deref(), Some("t-review"));
    let output = fs::read_to_string(created.0.join("out.txt")).unwrap();
    let (prefix, outputs) = output.split_at(output.find('{').unwrap());
    assert_eq!(prefix, "t-review feature/review ");
    let outputs: Value = serde_json::from_str(outputs).unwrap();
    assert_eq!(
        outputs["open"]["result"]["wtm.task_create"],
        json!({
            "status": "executed",
            "reference": "t-review",
            "branch": "feature/review",
            "worktrees": { "rails": created.0 },
        })
    );
    assert!(!first.0.join("out.txt").exists());
    let started = harness.sessions.started.lock().unwrap();
    assert_eq!(started.len(), 2);
    assert_eq!(started[1].resume, None);
}

#[test]
fn reusing_the_item_task_keeps_its_conversation() {
    let worktree = Scratch::new();
    let steps = r#"authorization: { allow: [task_create] }
steps:
  - id: implement
    agent: {}
  - id: open
    publish: wtm.task_create
  - id: repair
    agent: {}
"#;
    let listed = json!([{
        "id": "t1",
        "branchName": "wtm/demo/branch",
        "members": [{ "repoId": "r1", "path": worktree.0 }],
    }]);
    let harness = harness(steps, &worktree, TaskBridge(worktree.0.clone(), listed));

    let run = harness.run();

    assert_eq!(causes(&run), [None, None, None]);
    assert_eq!(run.task_id.as_deref(), Some("t1"));
    assert_eq!(harness.sessions.started.lock().unwrap().len(), 1);
}

#[test]
fn a_taskless_item_works_in_the_task_it_creates_mid_run() {
    let created = Scratch::new();
    let steps = r#"target: { workspace: Acme, task: none }
agent: { id: claude }
authorization: { allow: [task_create] }
steps:
  - id: triage
    agent: { result: verdict }
  - id: open
    publish:
      - wtm.task_create: { branch: "{steps.triage.result.summary}", repos: rails }
  - id: check
    command: [/bin/sh, -c, 'printf "%s %s" "$WTM_TASK_ID" "$1" > out.txt', sh, "{task.branch}"]
  - id: review
    agent: {}
"#;
    let mut harness = Harness::new(
        steps,
        FakeTasks::default(),
        FakeSessions::ending([replied(TRIAGED)]),
    );
    harness.executor = RoutineExecutor::new(
        harness.scratch.store(),
        Arc::new(DirectoryDefinitions(harness.scratch.0.join("automations"))),
        harness.tasks.clone(),
        harness.sessions.clone(),
        Arc::new(CliForge::default()),
        Arc::new(TaskBridge(created.0.clone(), json!([]))),
    );

    let run = harness.run();

    assert_eq!(causes(&run), [None, None, None, None]);
    assert_eq!(run.task_id.as_deref(), Some("t-review"));
    assert!(harness.tasks.created.lock().unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(created.0.join("out.txt")).unwrap(),
        "t-review feature/review"
    );
    let places = harness.sessions.places.lock().unwrap();
    assert!(places[0].is_scratch());
    assert_eq!(places[1].id, "t-review");
}

/// Creates tasks as `TaskBridge` does, in a workspace whose repository is a real clone.
struct CloneBridge {
    tasks: TaskBridge,
    clone: PathBuf,
    created: Mutex<usize>,
}

impl OperationsBridge for CloneBridge {
    fn call(&self, method: &str, params: Value) -> Value {
        if method == "task.create" {
            *self.created.lock().unwrap() += 1;
        }
        let mut answer = self.tasks.call(method, params);
        if method == "workspace.list" {
            answer["data"][0]["repos"][0]["localPath"] = json!(self.clone);
        }
        answer
    }
}

#[test]
fn a_taskless_item_waits_for_github_to_create_its_task_and_goes_on_after_a_restart() {
    let steps = r#"target: { workspace: Acme, task: none }
agent: { id: claude }
authorization: { allow: [task_create] }
steps:
  - id: open
    publish:
      - wtm.task_create: { branch: feature/review, repos: rails, from_remote: rails }
  - id: check
    command: [/bin/sh, -c, 'printf "%s" "$WTM_TASK_ID" > out.txt']
"#;
    let (remote, clone) = pushable();
    git(&clone.0, &["push", "-q", "origin", "HEAD:feature/review"]);
    let origin = remote.0.to_string_lossy().into_owned();
    let unreachable = "/nonexistent/wtm-remote";
    git(&clone.0, &["remote", "set-url", "origin", unreachable]);

    let mut harness = Harness::new(steps, FakeTasks::default(), FakeSessions::default());
    let outage = harness.scratch.0.join("gh-error");
    fs::write(&outage, "gh: HTTP 503").unwrap();
    let gh = harness.scratch.0.join("gh");
    let script = format!(
        "#!/bin/sh\nif [ -f '{0}' ]; then cat '{0}' >&2; exit 1; fi\n",
        outage.display()
    );
    write_executable(&gh, &script);
    let bridge = Arc::new(CloneBridge {
        tasks: TaskBridge(clone.0.clone(), json!([])),
        clone: clone.0.clone(),
        created: Mutex::default(),
    });
    let executor = |harness: &Harness| {
        RoutineExecutor::new(
            harness.scratch.store(),
            Arc::new(DirectoryDefinitions(harness.scratch.0.join("automations"))),
            harness.tasks.clone(),
            harness.sessions.clone(),
            Arc::new(CliForge::with(&gh.to_string_lossy(), isolated_git())),
            bridge.clone(),
        )
    };
    harness.executor = executor(&harness);

    let run = harness.run();

    let attempt = &run.items[0].steps[0];
    assert_eq!((attempt.attempt, attempt.status), (1, StepStatus::Waiting));
    let cause = attempt.cause.as_deref().unwrap();
    assert!(cause.starts_with("github_unreachable: "), "{cause}");
    assert_eq!(*bridge.created.lock().unwrap(), 0);

    let restarted = harness.rearm(executor(&harness), &run.id);
    git(&clone.0, &["remote", "set-url", "origin", &origin]);
    fs::remove_file(&outage).unwrap();
    harness.check_agent(&restarted);

    settles(&harness, &run.id, RunStatus::Completed);
    let run = harness.state(&run.id);
    assert_eq!(effects(&run, "open"), [EffectStatus::Executed]);
    assert_eq!(run.items[0].steps[0].attempt, 1);
    assert_eq!(run.task_id.as_deref(), Some("t-review"));
    assert_eq!(*bridge.created.lock().unwrap(), 1);
    assert_eq!(
        fs::read_to_string(clone.0.join("out.txt")).unwrap(),
        "t-review"
    );
}
