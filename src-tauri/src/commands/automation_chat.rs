//! Runs the sessions of automations in the chat registry. Kept outside both, so automations only
//! knows its `Sessions` port and chat only the sessions it is asked for.

use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, Runtime};

use super::agent_session::{AutomationItem, SettledRequest, TurnEnd};
use super::agents::permission::{PermissionPolicy, UnattendedPolicy};
use super::agents::Agents;
use super::automations::routine::{ResolvedTask, SessionLaunch, Sessions};
use super::automations::store::RunStore;
use super::chat::{ChatRegistry, HeadlessRequest, ItemTab, ModelSelection};

const DEFAULT_MODEL: &str = "default";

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

pub struct ChatSessions<R: Runtime>(pub AppHandle<R>);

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
            selection: ModelSelection {
                model: Some(agent.model.clone()).filter(|model| model != DEFAULT_MODEL),
                effort: agent.effort.clone(),
            },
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
        registry.settle_start(&session_id);
        Ok(session_id)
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
