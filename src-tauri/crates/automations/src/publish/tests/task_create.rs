use super::*;
use crate::outputs::attempt_result;

fn workspaces() -> Value {
    json!([
        { "id": "w0", "name": "Other", "repos": [] },
        { "id": "w1", "name": "Acme", "repos": [
            { "id": "r1", "name": "api", "localPath": "/repos/api" },
            { "id": "r2", "name": "web", "localPath": "/repos/web" },
        ] },
    ])
}

fn listed_task(id: &str, branch: &str, repos: &[&str], issue: Option<&str>) -> Value {
    let members: Vec<Value> = repos
        .iter()
        .map(|repo| json!({ "repoId": repo, "path": format!("/wt/{repo}/{branch}") }))
        .collect();
    let mut task = json!({ "id": id, "branchName": branch, "members": members });
    if let Some(issue) = issue {
        task["linearIssueId"] = json!(format!("id-{issue}"));
        task["linearIssueIdentifier"] = json!(issue);
    }
    task
}

/// Answers the workspaces, the listed tasks and creates or links tasks on the asked branch.
fn tasks_bridge(listed: Vec<Value>) -> FakeBridge {
    FakeBridge::answering(move |method, params| match method {
        "workspace.list" => ok(workspaces()),
        "task.list" => ok(json!(listed)),
        "task.create" => {
            let input = &params["input"];
            let repos: Vec<&str> = input["repoIds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|repo| repo.as_str().unwrap())
                .collect();
            let branch = input["branchName"].as_str().unwrap();
            json!({
                "ok": true,
                "data": listed_task("t2", branch, &repos, None),
                "warnings": [{ "stage": "open", "message": "Could not open the editor" }],
            })
        }
        "task.link-issue" => ok(listed_task(
            params["id"].as_str().unwrap(),
            "feature/review",
            &["r1", "r2"],
            params["issue"].as_str(),
        )),
        "task.log-append" => ok(json!({ "status": "appended" })),
        "task.chat" => ok(json!({ "conversationId": "c1" })),
        "linear.issue" => ok(json!({
            "id": "id-ENG-7",
            "identifier": params["issue"],
            "branchName": "me/eng-7-review",
        })),
        _ => panic!("unexpected call to {method}"),
    })
}

fn review() -> TaskCreateEffect {
    TaskCreateEffect {
        workspace: Some("{steps.triage.result.workspace}".into()),
        repos: vec!["{steps.triage.result.repos}".into()],
        branch: Some("{steps.triage.result.branch}".into()),
        from_remote: vec!["{steps.triage.result.repo}".into()],
        linear_issue: Some("{steps.triage.result.issue}".into()),
    }
}

fn triaged(issue: &str) -> Run {
    let mut run = Run::all();
    run.variables = [
        ("workspace", "Acme"),
        ("repos", "[\"web\", \"api\"]"),
        ("branch", " feature/review "),
        ("repo", "api"),
        ("issue", issue),
    ]
    .into_iter()
    .map(|(key, value)| (format!("steps.triage.result.{key}"), value.to_string()))
    .collect();
    run
}

fn methods(bridge: &FakeBridge) -> Vec<String> {
    bridge
        .calls()
        .into_iter()
        .map(|(method, _)| method)
        .collect()
}

fn call<'a>(bridge: &'a [(String, Value)], method: &str) -> &'a Value {
    &bridge
        .iter()
        .find(|(called, _)| called == method)
        .unwrap()
        .1
}

fn output(run: &Run) -> Value {
    attempt_result(run.recorded.borrow().iter()).unwrap()
}

#[test]
fn without_params_it_reuses_the_task_on_the_item_branch_and_works_in_it() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(tasks_bridge(vec![
        listed_task("t0", "other", &["r1"], None),
        listed_task("t1", "wtm/demo/1", &["r1"], None),
    ]));
    let run = Run::all();
    let mut publisher = publisher(&forge, &bridge);

    let (report, effects) = run.publish(
        &mut publisher,
        1,
        vec![Effect::TaskCreate(TaskCreateEffect::default())],
    );

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(effects[0].status, EffectStatus::Reconciled);
    assert_eq!(
        effects[0].detail.as_deref(),
        Some("A task is on wtm/demo/1")
    );
    assert_eq!(effects[0].reference.as_deref(), Some("t1"));
    assert_eq!(
        output(&run)["wtm.task_create"],
        json!({
            "status": "reconciled",
            "reference": "t1",
            "branch": "wtm/demo/1",
            "worktrees": { "api": "/wt/r1/wtm/demo/1" },
        })
    );
    assert_eq!(methods(&bridge), ["workspace.list", "task.list"]);
    let (task, created) = publisher.take_task().unwrap();
    assert_eq!((task.id.as_str(), created), ("t1", false));
    assert!(publisher.take_task().is_none());
}

#[test]
fn without_params_it_creates_the_task_on_the_exact_branch_with_the_bases() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(tasks_bridge(Vec::new()));
    let mut run = Run::all();
    run.bases = BTreeMap::from([("r1".into(), "origin/develop".into())]);
    let mut publisher = publisher(&forge, &bridge);

    let (report, effects) = run.publish(
        &mut publisher,
        1,
        vec![Effect::TaskCreate(TaskCreateEffect::default())],
    );

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(effects[0].status, EffectStatus::Executed);
    assert_eq!(effects[0].reference.as_deref(), Some("t2"));
    assert_eq!(effects[0].warnings, ["Could not open the editor"]);
    assert_eq!(
        call(&bridge.calls(), "task.create"),
        &json!({ "input": {
            "workspaceId": "w1",
            "branchName": "wtm/demo/1",
            "repoIds": ["r1"],
            "automationId": "demo",
            "exactBranch": true,
            "baseRefs": { "r1": "origin/develop" },
        } })
    );
    assert!(publisher.take_task().unwrap().1);
    assert!(forge.calls().is_empty());

    let unbased = Arc::new(tasks_bridge(Vec::new()));
    Run::all().publish(
        &mut super::publisher(&forge, &unbased),
        1,
        vec![Effect::TaskCreate(TaskCreateEffect::default())],
    );
    assert!(call(&unbased.calls(), "task.create")["input"]
        .get("baseRefs")
        .is_none());
}

#[test]
fn a_review_task_checks_out_the_remote_head_links_its_issue_and_takes_the_next_effects() {
    let mut forge = FakeForge::at("abc");
    forge.remote_head = Some("abc".into());
    let forge = Arc::new(forge);
    let bridge = Arc::new(tasks_bridge(Vec::new()));
    let run = triaged("ENG-7");
    let log = Effect::TaskLog {
        entry: "Reviewing in {task.id} on {task.branch}".into(),
    };
    let chat = Effect::ChatOpen(chat_open("Review"));
    let mut publisher = publisher(&forge, &bridge);

    let (report, effects) = run.publish(
        &mut publisher,
        1,
        vec![Effect::TaskCreate(review()), log, chat],
    );

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(
        effects[0].detail.as_deref(),
        Some("Created a task on feature/review; linked it to ENG-7")
    );
    let calls = bridge.calls();
    assert_eq!(
        call(&calls, "task.create"),
        &json!({ "input": {
            "workspaceId": "w1",
            "branchName": "feature/review",
            "repoIds": ["r2", "r1"],
            "automationId": "demo",
            "exactBranch": true,
            "baseRefs": { "r1": "origin/feature/review" },
        } })
    );
    assert_eq!(
        call(&calls, "task.link-issue"),
        &json!({ "id": "t2", "issue": "ENG-7" })
    );
    assert_eq!(
        call(&calls, "task.log-append")["entry"],
        "Reviewing in t2 on feature/review"
    );
    assert_eq!(call(&calls, "task.chat")["id"], "t2");
    assert_eq!(
        forge.calls(),
        ["remote_head feature/review", "remote_head feature/review"]
    );
}

#[test]
fn a_reused_task_follows_the_remote_head_and_keeps_its_issue() {
    let behind = |error: Option<&str>| {
        let mut forge = FakeForge::at("abc");
        forge.remote_head = Some("def".into());
        forge.fast_forward_error = error.map(String::from);
        Arc::new(forge)
    };
    let existing = listed_task("t1", "feature/review", &["r1"], Some("ENG-1"));

    let forge = behind(None);
    let bridge = Arc::new(tasks_bridge(vec![existing.clone()]));
    let run = triaged("ENG-7");
    let (_, effects) = run.publish(
        &mut publisher(&forge, &bridge),
        2,
        vec![Effect::TaskCreate(review())],
    );
    assert_eq!(effects[0].status, EffectStatus::Executed);
    assert_eq!(
        effects[0].detail.as_deref(),
        Some("fast-forwarded api to origin/feature/review")
    );
    assert_eq!(
        effects[0].warnings,
        [
            "The task keeps the Linear issue ENG-1 instead of ENG-7",
            "The task has no worktree for web",
        ]
    );
    assert_eq!(
        forge.calls(),
        [
            "remote_head feature/review",
            "fast_forward /wt/r1/feature/review feature/review"
        ]
    );
    assert!(!methods(&bridge).contains(&"task.create".to_string()));

    let forge = behind(Some("Not possible to fast-forward"));
    let bridge = Arc::new(tasks_bridge(vec![existing.clone()]));
    let (report, effects) = triaged("ENG-1").publish(
        &mut publisher(&forge, &bridge),
        2,
        vec![Effect::TaskCreate(review())],
    );
    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(effects[0].status, EffectStatus::Reconciled);
    assert_eq!(
        effects[0].warnings,
        [
            "The task has no worktree for web",
            "api stays where it is: Not possible to fast-forward",
        ]
    );

    let gone = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(tasks_bridge(vec![existing]));
    let (_, effects) = triaged("").publish(
        &mut publisher(&gone, &bridge),
        2,
        vec![Effect::TaskCreate(review())],
    );
    assert_eq!(
        effects[0].warnings[1],
        "api stays where it is: origin has no branch feature/review"
    );
}

#[test]
fn a_reused_task_without_an_issue_is_linked_to_it() {
    let mut forge = FakeForge::at("abc");
    forge.remote_head = Some("abc".into());
    let forge = Arc::new(forge);
    let bridge = Arc::new(tasks_bridge(vec![listed_task(
        "t1",
        "feature/review",
        &["r1", "r2"],
        None,
    )]));

    let (_, effects) = triaged("ENG-7").publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::TaskCreate(review())],
    );

    assert_eq!(effects[0].detail.as_deref(), Some("linked it to ENG-7"));
    assert!(effects[0].warnings.is_empty());
}

#[test]
fn a_branch_missing_on_origin_fails_before_creating_anything() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(tasks_bridge(Vec::new()));

    let (report, effects) = triaged("ENG-7").publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::TaskCreate(review())],
    );

    assert_eq!(report.outcome, StepOutcome::Failure);
    assert_eq!(
        report.cause.as_deref(),
        Some("origin of api has no branch feature/review")
    );
    assert_eq!(effects[0].status, EffectStatus::Failed);
    assert_eq!(methods(&bridge), ["workspace.list", "task.list"]);
}

#[test]
fn a_partial_creation_names_the_worktrees_it_left_and_does_not_move_the_item() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(FakeBridge::answering(|method, _| match method {
        "workspace.list" => ok(workspaces()),
        "task.list" => ok(json!([])),
        _ => json!({ "ok": false, "error": {
            "code": "create_failed",
            "message": "Some worktrees could not be created.",
            "details": { "completedMembers": [{ "repoId": "r1", "path": "/wt/api/x" }] },
        } }),
    }));
    let mut publisher = publisher(&forge, &bridge);

    let (report, _) = Run::all().publish(
        &mut publisher,
        1,
        vec![Effect::TaskCreate(TaskCreateEffect::default())],
    );

    assert_eq!(
        report.cause.as_deref(),
        Some("Some worktrees could not be created.; worktrees left on disk: /wt/api/x")
    );
    assert!(publisher.take_task().is_none());
}

#[test]
fn what_the_run_decides_must_name_a_workspace_repositories_and_a_valid_branch() {
    let forge = Arc::new(FakeForge::at("abc"));
    let cases = [
        ("workspace", "Missing", "There is no workspace Missing"),
        (
            "repos",
            "[\"api\", \"ios\"]",
            "Workspace Acme has no repository ios",
        ),
        ("repos", "[]", "repos rendered no repository"),
        ("repo", "ios", "Workspace Acme has no repository ios"),
        (
            "branch",
            "feature..review",
            "branch \"feature..review\" is not a valid git branch name",
        ),
    ];
    for (key, value, cause) in cases {
        let bridge = Arc::new(tasks_bridge(Vec::new()));
        let mut run = triaged("ENG-7");
        let name = format!("steps.triage.result.{key}");
        run.variables.retain(|(variable, _)| *variable != name);
        run.variables.push((name, value.into()));
        let effect = TaskCreateEffect {
            from_remote: if key == "repos" {
                Vec::new()
            } else {
                review().from_remote
            },
            ..review()
        };

        let (report, _) = run.publish(
            &mut publisher(&forge, &bridge),
            1,
            vec![Effect::TaskCreate(effect)],
        );

        assert_eq!(report.cause.as_deref(), Some(cause), "{key}={value}");
    }
}

/// An answer that replaces the usual one for its method.
type Override = fn(&str) -> Option<Value>;

#[test]
fn operation_failures_fail_the_effect() {
    let forge = Arc::new(FakeForge::at("abc"));
    let answering = |answer: Override| {
        Arc::new(FakeBridge::answering(move |method, params| {
            answer(method).unwrap_or_else(|| (tasks_bridge(Vec::new()).answer)(method, params))
        }))
    };
    let cases: [(Override, &str); 4] = [
        (
            |method| (method == "workspace.list").then(|| failure("offline")),
            "offline happened",
        ),
        (
            |method| (method == "task.list").then(|| failure("not_found")),
            "not_found happened",
        ),
        (
            |method| {
                (method == "task.list")
                    .then(|| ok(json!([{ "id": "t1", "branchName": "feature/review" }])))
            },
            "The app answered without a task",
        ),
        (
            |method| (method == "task.link-issue").then(|| failure("linear")),
            "linear happened",
        ),
    ];
    for (answer, cause) in cases {
        let bridge = answering(answer);
        let mut run = triaged("ENG-7");
        run.variables.retain(|(name, _)| !name.ends_with(".repo"));
        let effect = TaskCreateEffect {
            from_remote: Vec::new(),
            ..review()
        };
        let (report, _) = run.publish(
            &mut publisher(&forge, &bridge),
            1,
            vec![Effect::TaskCreate(effect)],
        );
        assert_eq!(report.cause.as_deref(), Some(cause));
    }
}

#[test]
fn a_test_run_shows_what_the_run_decided_without_resolving_it() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(silent());
    let mut run = triaged("ENG-7");
    run.staged = true;

    let (_, effects) = run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![
            Effect::TaskCreate(review()),
            Effect::TaskCreate(TaskCreateEffect {
                linear_issue: Some("".into()),
                ..TaskCreateEffect::default()
            }),
        ],
    );

    assert_eq!(
        effects[0].detail.as_deref(),
        Some(
            "Create or reuse the task on feature/review with web, api in Acme, checking out \
             origin/feature/review in api, linked to ENG-7"
        )
    );
    assert_eq!(
        effects[1].detail.as_deref(),
        Some("Create or reuse the task on wtm/demo/1")
    );
}

fn issue_task() -> TaskCreateEffect {
    TaskCreateEffect {
        repos: vec!["api".into()],
        linear_issue: Some("{steps.triage.result.issue}".into()),
        ..TaskCreateEffect::default()
    }
}

fn taskless(issue: &str) -> Run {
    let mut run = triaged(issue);
    run.taskless = true;
    run
}

#[test]
fn without_a_branch_or_task_it_creates_the_task_on_the_branch_linear_suggests_for_the_issue() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(tasks_bridge(Vec::new()));

    let (report, effects) = taskless("ENG-7").publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::TaskCreate(issue_task())],
    );

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(
        effects[0].detail.as_deref(),
        Some("Created a task on me/eng-7-review; linked it to ENG-7")
    );
    let calls = bridge.calls();
    assert_eq!(
        call(&calls, "linear.issue"),
        &json!({ "workspaceId": "w1", "issue": "ENG-7" })
    );
    assert_eq!(
        call(&calls, "task.create")["input"]["branchName"],
        "me/eng-7-review"
    );
}

#[test]
fn the_task_already_on_the_issue_branch_is_reused() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(tasks_bridge(vec![listed_task(
        "t1",
        "me/eng-7-review",
        &["r1"],
        Some("ENG-7"),
    )]));

    let (report, effects) = taskless("ENG-7").publish(
        &mut publisher(&forge, &bridge),
        2,
        vec![Effect::TaskCreate(issue_task())],
    );

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(effects[0].status, EffectStatus::Reconciled);
    assert_eq!(effects[0].reference.as_deref(), Some("t1"));
    assert_eq!(
        methods(&bridge),
        ["workspace.list", "linear.issue", "task.list"]
    );
}

#[test]
fn without_a_branch_or_task_an_empty_issue_or_one_without_a_branch_fails_the_effect() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(tasks_bridge(Vec::new()));
    let (report, _) = taskless(" ").publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::TaskCreate(issue_task())],
    );
    assert_eq!(
        report.cause.as_deref(),
        Some("linear_issue rendered no issue, and there is no branch to create the task on")
    );
    assert!(!methods(&bridge).contains(&"task.create".to_string()));

    let branchless = Arc::new(FakeBridge::answering(|method, params| match method {
        "linear.issue" => ok(json!({ "identifier": "ENG-7", "branchName": "" })),
        _ => (tasks_bridge(Vec::new()).answer)(method, params),
    }));
    let (report, _) = taskless("ENG-7").publish(
        &mut publisher(&forge, &branchless),
        1,
        vec![Effect::TaskCreate(issue_task())],
    );
    assert_eq!(
        report.cause.as_deref(),
        Some("Linear suggests no branch for ENG-7")
    );
}

#[test]
fn a_test_run_shows_a_placeholder_for_the_issue_branch() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(silent());
    let mut run = taskless("ENG-7");
    run.staged = true;

    let (_, effects) = run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::TaskCreate(issue_task())],
    );

    assert_eq!(
        effects[0].detail.as_deref(),
        Some("Create or reuse the task on <issue branch> with api, linked to ENG-7")
    );
    assert!(bridge.calls().is_empty());

    let (report, _) = run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::TaskCreate(TaskCreateEffect {
            linear_issue: None,
            ..issue_task()
        })],
    );
    assert_eq!(
        report.cause.as_deref(),
        Some("linear_issue rendered no issue, and there is no branch to create the task on")
    );
}

/// `origin` has the branch, but stops answering after `answers` queries.
fn origin_lost_after(answers: usize, out: Option<ServiceFailure>) -> Arc<FakeForge> {
    Arc::new(FakeForge {
        remote_head: Some("abc".into()),
        remote_error: Some(github_error(ServiceFailure::Transient)),
        remote_answers: answers,
        out: out.map(github_error),
        ..FakeForge::at("abc")
    })
}

fn origin_back() -> Arc<FakeForge> {
    Arc::new(FakeForge {
        remote_head: Some("abc".into()),
        ..FakeForge::at("abc")
    })
}

fn creations(bridge: &FakeBridge) -> usize {
    let called = methods(bridge);
    called
        .iter()
        .filter(|method| *method == "task.create")
        .count()
}

#[test]
fn a_task_whose_origin_cannot_be_read_waits_for_github_before_creating_anything() {
    let forge = origin_lost_after(0, Some(ServiceFailure::Transient));
    let bridge = Arc::new(tasks_bridge(Vec::new()));
    let run = triaged("");
    let effects = vec![Effect::TaskCreate(review())];
    let mut held = publisher(&forge, &bridge);

    let (published, recorded) = run.try_publish(&mut held, 1, effects.clone());

    assert_eq!(published.unwrap_err().block.kind, BlockKind::Unreachable);
    assert_eq!(recorded, []);
    assert!(held.take_task().is_none());
    assert_eq!(creations(&bridge), 0);

    let (report, recorded) = run.publish(&mut publisher(&origin_back(), &bridge), 1, effects);
    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(statuses(&recorded), [EffectStatus::Executed]);
    assert_eq!(creations(&bridge), 1);
}

#[test]
fn an_unreadable_origin_while_github_answers_fails_the_effect() {
    let bridge = Arc::new(tasks_bridge(Vec::new()));

    let (report, recorded) = triaged("").publish(
        &mut publisher(&origin_lost_after(0, None), &bridge),
        1,
        vec![Effect::TaskCreate(review())],
    );

    assert_eq!(report.cause.as_deref(), Some("Transient"));
    assert_eq!(statuses(&recorded), [EffectStatus::Failed]);
    assert_eq!(creations(&bridge), 0);
}

#[test]
fn a_task_created_before_github_went_out_is_reused_when_it_is_back() {
    let run = triaged("");
    let effects = vec![Effect::TaskCreate(review())];
    let bridge = Arc::new(tasks_bridge(Vec::new()));
    let forge = origin_lost_after(1, Some(ServiceFailure::Transient));

    let (published, recorded) =
        run.try_publish(&mut publisher(&forge, &bridge), 1, effects.clone());

    assert_eq!(published.unwrap_err().block.kind, BlockKind::Unreachable);
    assert_eq!(recorded, []);
    assert_eq!(creations(&bridge), 1);

    let created = listed_task("t2", "feature/review", &["r2", "r1"], None);
    let bridge = Arc::new(tasks_bridge(vec![created]));
    let (report, recorded) = run.publish(&mut publisher(&origin_back(), &bridge), 1, effects);
    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(recorded[0].reference.as_deref(), Some("t2"));
    assert_eq!(creations(&bridge), 0);
}

/// How a creation that fails in the app ends while GitHub is out.
fn failed_creation(effect: TaskCreateEffect) -> Result<StepReport, Box<ServiceOut>> {
    let forge = Arc::new(FakeForge {
        remote_head: Some("abc".into()),
        out: Some(github_error(ServiceFailure::Transient)),
        ..FakeForge::at("abc")
    });
    let bridge = Arc::new(FakeBridge::answering(|method, _| match method {
        "workspace.list" => ok(workspaces()),
        "task.list" => ok(json!([])),
        _ => failure("create_failed"),
    }));
    let effects = vec![Effect::TaskCreate(effect)];
    triaged("")
        .try_publish(&mut publisher(&forge, &bridge), 1, effects)
        .0
}

#[test]
fn a_checkout_of_origin_that_fails_while_github_is_out_waits() {
    let block = failed_creation(review()).unwrap_err().block;
    assert_eq!(block.kind, BlockKind::Unreachable);
}

#[test]
fn a_creation_that_needs_nothing_from_origin_fails_even_while_github_is_out() {
    let report = failed_creation(TaskCreateEffect {
        from_remote: Vec::new(),
        ..review()
    });
    assert_eq!(
        report.unwrap().cause.as_deref(),
        Some("create_failed happened")
    );
}

fn unreachable_linear() -> Value {
    linear_failure(json!({ "service": "linear", "failure": "transient" }))
}

/// How `effect` ends when Linear does not answer `method`, with how many tasks it created.
fn created_without_linear(
    method: &'static str,
    effect: TaskCreateEffect,
) -> (Result<StepReport, Box<ServiceOut>>, usize) {
    let answers = tasks_bridge(Vec::new());
    let mut other_workspace = workspaces()[1].clone();
    other_workspace["id"] = json!("w2");
    let bridge = Arc::new(FakeBridge::answering(move |called, params| {
        if called == method {
            unreachable_linear()
        } else if called == "workspace.list" {
            ok(json!([other_workspace]))
        } else {
            answers.call(called, params.clone())
        }
    }));
    let linear = Arc::new(FakeLinear::out(ServiceFailure::Transient));
    let mut publisher = publisher_with(&origin_back(), &bridge, &linear);
    let mut run = triaged("ENG-7");
    run.taskless = true;
    let (published, recorded) =
        run.try_publish(&mut publisher, 1, vec![Effect::TaskCreate(effect)]);
    assert_eq!(recorded, []);
    (published, creations(&bridge))
}

#[test]
fn a_task_waits_for_the_linear_of_its_own_workspace_to_name_its_branch() {
    let (published, created) = created_without_linear(
        "linear.issue",
        TaskCreateEffect {
            branch: None,
            ..review()
        },
    );

    let out = published.unwrap_err();
    assert_eq!(out.service, linear("w2"));
    assert_eq!(out.block.kind, BlockKind::Unreachable);
    assert_eq!(created, 0);
}

#[test]
fn a_task_linear_could_not_link_waits_for_it() {
    let (published, created) = created_without_linear("task.link-issue", review());

    assert_eq!(published.unwrap_err().service, linear("w2"));
    assert_eq!(created, 1);
}
