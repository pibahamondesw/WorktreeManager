//! The executor's ports in the running app: definitions from the automations directory, tasks
//! through the frontend Operations over the CLI bridge and sessions in the chat registry.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, Runtime};

use super::super::definition::{self, AutomationDefinition};
use super::super::publish::CliForge;
use super::super::store::RunStore;
use super::{
    Definitions, NewTask, OperationsBridge, ResolvedTask, RoutineExecutor, SessionLaunch, Sessions,
    TaskFailure, Tasks,
};
use crate::commands::agents::permission::{PermissionPolicy, UnattendedPolicy};
use crate::commands::agents::Agents;
use crate::commands::chat::tabs::AutomationItem;
use crate::commands::chat::{ChatRegistry, HeadlessRequest, ItemTab, SettledRequest, TurnEnd};

const DEFAULT_MODEL: &str = "default";
/// Tells the main window, with the automation's name, to reload its runs and Inbox.
pub(crate) const RUNS_CHANGED_EVENT: &str = "automation-runs-changed";

impl RoutineExecutor {
    /// Tasks, Linear and task log effects go through `bridge`, the frontend Operations the CLI
    /// also uses. Its live turns become app state, where recorded decisions are steered into.
    pub fn of<R: Runtime>(
        app: &AppHandle<R>,
        bridge: Arc<dyn OperationsBridge>,
    ) -> Result<Self, String> {
        let handle = app.clone();
        let executor = Self::new(
            RunStore::of(app)?,
            Arc::new(AppDefinitions(app.clone())),
            Arc::new(BridgeTasks(bridge.clone())),
            Arc::new(ChatSessions(app.clone())),
            Arc::new(CliForge::default()),
            bridge,
        )
        .on_runs_changed(Arc::new(move |name| {
            let _ = handle.emit_to("main", RUNS_CHANGED_EVENT, name);
        }));
        app.manage(executor.live_turns().clone());
        Ok(executor)
    }
}

struct AppDefinitions<R: Runtime>(AppHandle<R>);

impl<R: Runtime> Definitions for AppDefinitions<R> {
    fn current(&self, name: &str) -> Option<AutomationDefinition> {
        definition::load_current(&self.0)
            .ok()?
            .into_iter()
            .find(|entry| entry.name == name)?
            .definition
    }

    fn kept(&self, name: &str, text: &str) -> Option<AutomationDefinition> {
        definition::load_kept(&self.0, name, text)
    }
}

struct BridgeTasks(Arc<dyn OperationsBridge>);

impl Tasks for BridgeTasks {
    fn create(&self, task: &NewTask) -> Result<ResolvedTask, TaskFailure> {
        let mut input = json!({
            "workspaceId": task.workspace_id,
            "branchName": task.branch,
            "repoIds": task.repo_ids,
            "automationId": task.automation,
        });
        if !task.bases.is_empty() {
            input["baseRefs"] = json!(task.bases);
        }
        if let Some(issue) = &task.linear_issue {
            input["linearIssue"] = json!(issue);
        }
        resolved(self.0.call("task.create", json!({ "input": input })))
    }

    fn get(&self, task_id: &str) -> Result<ResolvedTask, TaskFailure> {
        resolved(self.0.call("task.get", json!({ "id": task_id })))
    }

    fn find(&self, workspace_id: &str, branch: &str) -> Result<Option<ResolvedTask>, TaskFailure> {
        let listed = self
            .0
            .call("task.list", json!({ "workspaceId": workspace_id }));
        if listed["ok"] != true {
            return Err(failure_of(&listed));
        }
        let tasks = listed["data"].as_array().into_iter().flatten();
        let found = tasks
            .filter(|task| task["branchName"] == branch)
            .find_map(|task| task["id"].as_str());
        found.map(|task_id| self.get(task_id)).transpose()
    }

    fn link_issue(&self, task_id: &str, identifier: &str) -> Result<ResolvedTask, TaskFailure> {
        resolved(self.0.call(
            "task.link-issue",
            json!({ "id": task_id, "issue": identifier }),
        ))
    }
}

/// Reads an Operations response; a failed creation lists the worktrees it left on disk.
pub(in crate::commands::automations) fn resolved(
    response: Value,
) -> Result<ResolvedTask, TaskFailure> {
    if response["ok"] == true {
        return task_of(&response["data"])
            .ok_or_else(|| TaskFailure::new("The app answered without a task"));
    }
    Err(failure_of(&response))
}

fn failure_of(response: &Value) -> TaskFailure {
    let error = &response["error"];
    let details = &error["details"];
    let members = details["completedMembers"]
        .as_array()
        .or_else(|| details["task"]["members"].as_array());
    TaskFailure {
        message: error["message"]
            .as_str()
            .unwrap_or("The task could not be resolved")
            .to_string(),
        worktrees: members.map(|members| paths(members)).unwrap_or_default(),
        missing: error["code"] == "not_found",
    }
}

pub(in crate::commands::automations) fn task_of(task: &Value) -> Option<ResolvedTask> {
    let members = task["members"].as_array()?;
    let repo_ids = members
        .iter()
        .map(|member| member["repoId"].as_str().map(String::from))
        .collect::<Option<_>>()?;
    Some(ResolvedTask {
        id: task["id"].as_str()?.to_string(),
        branch: task["branchName"].as_str()?.to_string(),
        folders: Some(paths(members)).filter(|folders| !folders.is_empty())?,
        repo_ids,
        linear_issue_id: task["linearIssueId"].as_str().map(String::from),
    })
}

fn paths(members: &[Value]) -> Vec<String> {
    members
        .iter()
        .filter_map(|member| member["path"].as_str().map(String::from))
        .collect()
}

/// The run log records the item as completed, failed or canceled.
fn item_ended<R: Runtime>(app: &AppHandle<R>, item: &AutomationItem) -> bool {
    RunStore::of(app)
        .and_then(|store| store.run(&item.automation, &item.run_id))
        .is_ok_and(|run| {
            run.items
                .iter()
                .any(|logged| logged.id == item.item && logged.status.is_terminal())
        })
}

struct ChatSessions<R: Runtime>(AppHandle<R>);

impl<R: Runtime> Sessions for ChatSessions<R> {
    fn available(&self, agent: &str) -> bool {
        Agents::of(&self.0)
            .get(agent)
            .is_ok_and(|adapter| adapter.installed())
    }

    fn start(&self, task: &ResolvedTask, launch: &SessionLaunch) -> Result<String, String> {
        let registry = self.0.state::<ChatRegistry>();
        let agent = &launch.agent;
        let request = HeadlessRequest {
            folders: task.folders.clone(),
            resume: launch.resume.clone(),
            fork: None,
            output_schema: launch.output_schema.clone(),
            env: launch.env.clone(),
            name: Some(launch.name.clone()),
        };
        let policy = PermissionPolicy::Unattended(UnattendedPolicy {
            grants: launch.grants.clone(),
            read_only: launch.read_only,
            ..agent.permission.clone()
        });
        let session_id = match launch.task_tab.as_ref().filter(|_| !task.is_scratch()) {
            Some(item) => {
                let tab = ItemTab {
                    item,
                    ended: &|item| item_ended(&self.0, item),
                };
                registry.start_in_task_tab(&self.0, &task.id, &agent.id, request, policy, tab)?
            }
            None => registry.start_headless(&self.0, &task.id, &agent.id, request, policy)?,
        };
        let model = Some(agent.model.as_str()).filter(|model| *model != DEFAULT_MODEL);
        registry
            .configure_agent(&session_id, model, agent.effort.as_deref())
            .inspect_err(|_| registry.close(&session_id))
            .map(|()| session_id)
    }

    fn run_turn(&self, session_id: &str, prompt: &str, timeout: Duration) -> TurnEnd {
        self.0
            .state::<ChatRegistry>()
            .run_turn(session_id, prompt, Instant::now() + timeout)
    }

    fn conversation(&self, session_id: &str) -> Option<String> {
        self.0.state::<ChatRegistry>().conversation(session_id)
    }

    fn close(&self, session_id: &str) {
        self.0.state::<ChatRegistry>().close(session_id);
    }

    fn settled_requests(&self, session_id: &str) -> Vec<SettledRequest> {
        self.0.state::<ChatRegistry>().settled_requests(session_id)
    }

    fn steer(&self, agent: &str, session_id: &str, message: &str) -> bool {
        let steers = Agents::of(&self.0)
            .get(agent)
            .is_ok_and(|adapter| adapter.capabilities().steer);
        steers
            && self
                .0
                .state::<ChatRegistry>()
                .steer(session_id, message)
                .unwrap_or(false)
    }

    fn interrupt(&self, session_id: &str) {
        if let Err(error) = self.0.state::<ChatRegistry>().interrupt(session_id) {
            log::warn!("Could not stop automation session {session_id}: {error}");
        }
    }
}

#[cfg(test)]
mod tests;
