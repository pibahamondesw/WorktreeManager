use crate::scheduler::Executor;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{App, Listener};

use super::*;
use crate::agent_catalog::{fixtures::missing_agents, AgentCatalog};
use crate::routine::tests::FakeSessions;
use crate::routine::{LinkedIssue, LiveTurns};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = PathBuf::from(format!("/tmp/wtm-routine-app-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(fs::canonicalize(&dir).unwrap())
    }

    fn app(&self) -> App<MockRuntime> {
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = self.0.join("data").to_string_lossy().into_owned();
        mock_builder()
            .manage(AgentCatalog::new(missing_agents))
            .build(context)
            .unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn executor(app: &App<MockRuntime>) -> RoutineExecutor {
    let bridge = Arc::new(FakeBridge(|_| Value::Null));
    RoutineExecutor::of(app.handle(), bridge, Arc::new(FakeSessions::default())).unwrap()
}

struct FakeBridge(fn(&str) -> Value);

impl OperationsBridge for FakeBridge {
    fn call(&self, method: &str, params: Value) -> Value {
        let expected = match method {
            "task.create" => json!({ "input": {
                "workspaceId": "w1",
                "branchName": "wtm/demo/1a2b3c4d",
                "repoIds": ["r1", "r2"],
                "automationId": "demo",
                "baseRefs": { "r2": "origin/develop" },
            } }),
            _ => json!({ "id": "t1" }),
        };
        assert_eq!(params, expected);
        (self.0)(method)
    }
}

fn new_task() -> NewTask {
    NewTask {
        workspace_id: "w1".into(),
        branch: "wtm/demo/1a2b3c4d".into(),
        repo_ids: vec!["r1".into(), "r2".into()],
        bases: BTreeMap::from([("r2".into(), "origin/develop".into())]),
        automation: "demo".into(),
        linear_issue: None,
    }
}

#[test]
fn bridge_tasks_go_through_the_frontend_operations() {
    let tasks = BridgeTasks(Arc::new(FakeBridge(|method| match method {
        "task.create" => json!({ "ok": true, "data": {
            "id": "t1",
            "branchName": "wtm/demo/1a2b3c4d",
            "members": [
                { "repoId": "r1", "path": "/w/rails" },
                { "repoId": "r2", "path": "/w/api" },
            ],
        } }),
        _ => json!({ "ok": false, "error": {
            "code": "persist_failed",
            "message": "Worktrees exist but the task could not be saved.",
            "details": { "task": { "members": [{ "path": "/w/rails" }] } },
        } }),
    })));

    assert_eq!(
        tasks.create(&new_task()),
        Ok(ResolvedTask {
            id: "t1".into(),
            branch: "wtm/demo/1a2b3c4d".into(),
            folders: vec!["/w/rails".into(), "/w/api".into()],
            repo_ids: vec!["r1".into(), "r2".into()],
            linear_issue_id: None,
        })
    );
    assert_eq!(
        tasks.get("t1"),
        Err(TaskFailure {
            message: "Worktrees exist but the task could not be saved.".into(),
            worktrees: vec!["/w/rails".into()],
            missing: false,
            temporary: false,
        })
    );
}

#[test]
fn bridge_answers_need_a_task_with_worktrees() {
    assert_eq!(
        resolved(json!({ "ok": true, "data": { "id": "t1", "branchName": "b", "members": [] } })),
        Err(TaskFailure::new("The app answered without a task"))
    );
    assert_eq!(
        resolved(json!({ "ok": false, "error": {
            "details": { "completedMembers": [{ "path": "/w/rails" }, {}] },
        } })),
        Err(TaskFailure {
            message: "The task could not be resolved".into(),
            worktrees: vec!["/w/rails".into()],
            missing: false,
            temporary: false,
        })
    );
    assert_eq!(
        resolved(json!({ "ok": false })),
        Err(TaskFailure::new("The task could not be resolved"))
    );
    assert_eq!(
        resolved(
            json!({ "ok": false, "error": { "code": "not_found", "message": "Task not found." } })
        ),
        Err(TaskFailure {
            message: "Task not found.".into(),
            worktrees: Vec::new(),
            missing: true,
            temporary: false,
        })
    );
}

#[test]
fn a_task_a_service_out_of_reach_held_up_may_succeed_later() {
    let failed = |failure: &str| {
        let details = json!({ "service": "linear", "failure": failure });
        resolved(json!({ "ok": false, "error": { "message": "No", "details": details } }))
    };
    assert!(failed("transient").unwrap_err().temporary);
    assert!(!failed("unauthenticated").unwrap_err().temporary);
}

fn write_definition(data_dir: &Path, automations: &Path) {
    let folder = automations.join("demo");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("AUTOMATION.md"),
        "---\nschema: 1\nname: demo\ntarget: { workspace: Acme, repos: [rails] }\nagent: { id: claude }\n---\nDo it.\n",
    )
    .unwrap();
    fs::create_dir_all(data_dir).unwrap();
    fs::write(
        data_dir.join("store.json"),
        json!({
            "automationsDir": automations,
            "workspaces": [{ "id": "w1", "name": "Acme", "repos": [{ "id": "r1", "name": "rails" }] }],
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn app_definitions_read_the_valid_definitions_of_the_directory() {
    let scratch = Scratch::new();
    write_definition(&scratch.0.join("data"), &scratch.0.join("automations"));
    let app = scratch.app();
    let definitions = AppDefinitions(app.handle().clone());
    let current = definitions.current("demo").unwrap();
    assert_eq!(current.name, "demo");
    assert!(definitions.current("absent").is_none());
    let text = fs::read_to_string(scratch.0.join("automations/demo/AUTOMATION.md")).unwrap();
    assert_eq!(definitions.kept("demo", &text).unwrap().hash, current.hash);
    assert!(definitions.kept("demo", "Not a definition").is_none());
    executor(&app);
    assert!(app.try_state::<LiveTurns>().is_some());
}

#[test]
fn the_app_executor_tells_the_main_window_which_automation_changed() {
    let scratch = Scratch::new();
    let app = scratch.app();
    let changed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = changed.clone();
    app.listen_any(RUNS_CHANGED_EVENT, move |event| {
        seen.lock().unwrap().push(event.payload().to_string());
    });
    let executor = executor(&app);
    (executor.runs_changed)("demo");
    Executor::inbox_changed(&executor, "other");
    assert_eq!(*changed.lock().unwrap(), [r#""demo""#, r#""other""#]);
}

struct ScriptedBridge(fn(&str, &Value) -> Value);

impl OperationsBridge for ScriptedBridge {
    fn call(&self, method: &str, params: Value) -> Value {
        (self.0)(method, &params)
    }
}

#[test]
fn bridge_tasks_find_the_workspace_task_on_a_branch() {
    let tasks = BridgeTasks(Arc::new(ScriptedBridge(|method, params| {
        match (method, params["workspaceId"].as_str()) {
            ("task.list", Some("w1")) => json!({ "ok": true, "data": [
                { "id": "t0", "branchName": "other" },
                { "id": "t2", "branchName": "wtm/demo/a" },
            ] }),
            ("task.list", _) => json!({ "ok": false, "error": { "message": "No workspace" } }),
            _ => {
                assert_eq!(params, &json!({ "id": "t2" }));
                json!({ "ok": true, "data": {
                    "id": "t2",
                    "branchName": "wtm/demo/a",
                    "members": [{ "repoId": "r1", "path": "/w/a" }],
                } })
            }
        }
    })));

    assert_eq!(
        tasks.find("w1", "wtm/demo/a"),
        Ok(Some(ResolvedTask {
            id: "t2".into(),
            branch: "wtm/demo/a".into(),
            folders: vec!["/w/a".into()],
            repo_ids: vec!["r1".into()],
            linear_issue_id: None,
        }))
    );
    assert_eq!(tasks.find("w1", "wtm/demo/b"), Ok(None));
    assert_eq!(
        tasks.find("w9", "wtm/demo/a"),
        Err(TaskFailure::new("No workspace"))
    );
}

fn issue() -> LinkedIssue {
    LinkedIssue {
        id: "i1".into(),
        identifier: "ENG-1".into(),
        title: "Lint: unit 1".into(),
    }
}

#[test]
fn bridge_tasks_link_the_linear_issue_as_the_cli_does() {
    let tasks = BridgeTasks(Arc::new(ScriptedBridge(|method, params| {
        let expected = match method {
            "task.create" => json!({ "input": {
                "workspaceId": "w1",
                "branchName": "me/eng-1",
                "repoIds": ["r1"],
                "automationId": "demo",
                "linearIssue": { "id": "i1", "identifier": "ENG-1", "title": "Lint: unit 1" },
                "startIssue": false,
            } }),
            "task.link-issue" => json!({ "id": "t2", "issue": "ENG-1" }),
            _ => panic!("unexpected {method}"),
        };
        assert_eq!(params, &expected);
        json!({ "ok": true, "data": {
            "id": "t2",
            "branchName": "me/eng-1",
            "members": [{ "repoId": "r1", "path": "/w/a" }],
            "linearIssueId": "i1",
        } })
    })));
    let linked = ResolvedTask {
        id: "t2".into(),
        branch: "me/eng-1".into(),
        folders: vec!["/w/a".into()],
        repo_ids: vec!["r1".into()],
        linear_issue_id: Some("i1".into()),
    };

    let created = tasks.create(&NewTask {
        workspace_id: "w1".into(),
        branch: "me/eng-1".into(),
        repo_ids: vec!["r1".into()],
        bases: BTreeMap::new(),
        automation: "demo".into(),
        linear_issue: Some(issue()),
    });

    assert_eq!(created, Ok(linked.clone()));
    assert_eq!(tasks.link_issue("t2", "ENG-1"), Ok(linked));
}
