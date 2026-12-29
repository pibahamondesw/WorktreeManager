//! The concurrency key of each run: `concurrency.max_runs` counts the active runs that share it.

#[cfg(test)]
mod tests;

use serde_json::Value;

use super::definition::{AutomationDefinition, TaskMode};
use super::routine::render_partially;
use super::store::events::{RunSource, RunState, RunTrigger};
use super::store::{AutomationState, RunStore};

const TASK_KEY: &str = "task:{task.id}";
const AUTOMATION_KEY: &str = "{automation}";

/// How an automation keys its runs.
#[cfg_attr(test, derive(Default))]
pub struct ConcurrencyKeys {
    /// `concurrency.key`, or the default of a target that works in an existing task. Without one,
    /// events take their natural key and other runs share the automation's.
    template: Option<String>,
    existing_task: Option<String>,
    automation: String,
    variables: Vec<(String, String)>,
}

impl ConcurrencyKeys {
    /// The variables have the values changed in `state`.
    pub fn of(definition: &AutomationDefinition, state: &AutomationState) -> Self {
        let target = &definition.target;
        let default = (target.task == TaskMode::Existing).then(|| TASK_KEY.to_string());
        Self {
            template: definition.concurrency.key.clone().or(default),
            existing_task: target.existing_task.clone(),
            automation: definition.name.clone(),
            variables: definition.template_variables(&state.changed_variables()),
        }
    }

    pub fn key(&self, trigger: &RunTrigger, payload: Option<&Value>) -> String {
        match &self.template {
            Some(template) => self.render(template, trigger),
            None => natural_key(trigger, payload)
                .unwrap_or_else(|| self.render(AUTOMATION_KEY, trigger)),
        }
    }

    /// The `active` runs that share `key`.
    pub fn sharing<'a>(
        &self,
        store: &RunStore,
        active: &'a [RunState],
        key: &str,
    ) -> Vec<&'a RunState> {
        let shares = |run: &&RunState| self.key_of(store, run).as_deref() == Some(key);
        active.iter().filter(shares).collect()
    }

    /// The key the run was claimed with; for a run older than recorded keys, the one it would take
    /// now.
    fn key_of(&self, store: &RunStore, run: &RunState) -> Option<String> {
        run.concurrency_key.clone().or_else(|| {
            let payload = store.payload(&self.automation, &run.id).ok().flatten();
            Some(self.key(run.trigger.as_ref()?, payload.as_ref()))
        })
    }

    /// A run no task was given to keeps `{task.id}` as written, and fails before it works.
    fn render(&self, template: &str, trigger: &RunTrigger) -> String {
        let mut variables = self.variables.clone();
        variables.push(("automation".into(), self.automation.clone()));
        let task = self.task(trigger).map(|id| ("task.id".into(), id.clone()));
        variables.extend(task);
        render_partially(template, &variables).0
    }

    /// A called run works in its caller's task, whatever the target names.
    fn task<'a>(&'a self, trigger: &'a RunTrigger) -> Option<&'a String> {
        let brought = trigger.task_id.as_ref();
        match trigger.source {
            RunSource::Call => brought,
            _ => self.existing_task.as_ref().or(brought),
        }
    }
}

/// The task, pull request or thread an event is about.
fn natural_key(trigger: &RunTrigger, payload: Option<&Value>) -> Option<String> {
    if trigger.source != RunSource::Event {
        return None;
    }
    if let Some(task) = &trigger.task_id {
        return Some(format!("task:{task}"));
    }
    let payload = payload?;
    let subject = payload["concurrencyKey"].as_str()?;
    Some(match payload["repo"].as_str() {
        Some(repo) => format!("{repo}:{subject}"),
        None => subject.to_string(),
    })
}
